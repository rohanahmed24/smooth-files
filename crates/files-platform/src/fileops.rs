//! File mutations on one dedicated STA worker. Requests and replies own their paths; no COM
//! interface or borrowed buffer crosses a thread boundary.

use smooth_core::files::{collision_name, validate_name};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_DIRECTORY};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem, SHCreateItemFromParsingName, FILEOPERATION_FLAGS, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Rename,
    NewFolder,
    Recycle,
    PermanentDelete,
}

#[derive(Clone, Debug)]
pub enum FileOp {
    Copy { sources: Vec<PathBuf>, destination: PathBuf },
    Move { sources: Vec<PathBuf>, destination: PathBuf },
    Rename { source: PathBuf, name: String },
    NewFolder { folder: PathBuf, base: String },
    Delete { paths: Vec<PathBuf>, permanent: bool },
}

impl FileOp {
    pub fn kind(&self) -> OpKind {
        match self {
            FileOp::Copy { .. } => OpKind::Copy,
            FileOp::Move { .. } => OpKind::Move,
            FileOp::Rename { .. } => OpKind::Rename,
            FileOp::NewFolder { .. } => OpKind::NewFolder,
            FileOp::Delete { permanent: false, .. } => OpKind::Recycle,
            FileOp::Delete { permanent: true, .. } => OpKind::PermanentDelete,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct OpOutcome {
    pub created: Option<PathBuf>,
}

pub type OpResult = Result<OpOutcome, String>;

pub struct OpDone {
    pub id: u64,
    pub kind: OpKind,
    pub result: OpResult,
}

struct Job {
    id: u64,
    op: FileOp,
    done: Box<dyn FnOnce(OpDone) + Send>,
}

static QUEUE: OnceLock<Mutex<Option<Sender<Job>>>> = OnceLock::new();

fn queue() -> &'static Mutex<Option<Sender<Job>>> {
    QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("files-ops".into()).spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let initialized = com.0 >= 0;
            while let Ok(job) = rx.recv() {
                let kind = job.op.kind();
                let result = if initialized { unsafe { execute(job.op) } } else { Err(format!("COM initialization failed (0x{:08X})", com.0)) };
                (job.done)(OpDone { id: job.id, kind, result });
            }
            if initialized {
                unsafe { CoUninitialize() };
            }
        });
        let slot = match spawned {
            Ok(_) => Some(tx),
            Err(_) => None,
        };
        Mutex::new(slot)
    })
}

/// Queue work for the STA thread. The callback runs on that thread after every COM interface has
/// been released; callers normally post the result back to the UI.
pub fn submit(id: u64, op: FileOp, done: impl FnOnce(OpDone) + Send + 'static) -> Result<(), String> {
    let sender = queue().lock().unwrap_or_else(|e| e.into_inner()).clone();
    match sender {
        Some(tx) => tx.send(Job { id, op, done: Box::new(done) }).map_err(|_| "The file operation worker has stopped".into()),
        None => Err("The file operation worker could not be started".into()),
    }
}

/// Flags are pure policy so tests can check recycle safety without touching the Recycle Bin.
pub(crate) fn flags_for(op: &FileOp) -> Result<FILEOPERATION_FLAGS, String> {
    let base = FOF_SILENT.0 | FOF_NOERRORUI.0 | FOF_NOCONFIRMMKDIR.0;
    let flags = match op {
        FileOp::Copy { .. } | FileOp::Move { .. } => base | FOF_NOCONFIRMATION.0 | FOF_RENAMEONCOLLISION.0,
        FileOp::Rename { .. } | FileOp::NewFolder { .. } => base | FOF_NOCONFIRMATION.0,
        FileOp::Delete { permanent: true, .. } => base | FOF_NOCONFIRMATION.0 | FOFX_EARLYFAILURE.0,
        // Never suppress confirmation for recycling: if Windows cannot recycle the item, the user
        // must see and explicitly accept the fallback instead of silently losing it.
        FileOp::Delete { permanent: false, .. } => base | FOFX_EARLYFAILURE.0 | FOF_ALLOWUNDO.0 | FOFX_RECYCLEONDELETE.0,
    };
    Ok(FILEOPERATION_FLAGS(flags))
}

fn checked_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("Nothing was selected".into());
    }
    if paths.iter().any(|p| !p.is_absolute() || p.parent().is_none()) {
        return Err("Only full paths can be changed".into());
    }
    Ok(())
}

fn item(path: &Path) -> Result<IShellItem, String> {
    let h: HSTRING = path.as_os_str().into();
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&h, None::<&windows::Win32::System::Com::IBindCtx>) }.map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    Ok(item)
}

fn fixed_drive(path: &Path) -> bool {
    let Some(std::path::Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let root = format!("{}\\", prefix.as_os_str().to_string_lossy());
    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { GetDriveTypeW(PCWSTR::from_raw(wide.as_ptr())) == 3 }
}

fn child(parent: &Path, name: &str) -> Result<PathBuf, String> {
    validate_name(name).map_err(|e| e.to_string())?;
    Ok(parent.join(name))
}

fn free_folder_name(folder: &Path, base: &str) -> Result<(String, PathBuf), String> {
    validate_name(base).map_err(|e| e.to_string())?;
    for attempt in 1..=9999 {
        let name = collision_name(base, true, attempt);
        validate_name(&name).map_err(|e| e.to_string())?;
        let candidate = folder.join(&name);
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((name, candidate)),
            Err(e) => return Err(format!("Cannot check {}: {e}", candidate.display())),
        }
    }
    Err("Could not find a free folder name".into())
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn execute(op: FileOp) -> OpResult {
    let flags = flags_for(&op)?;
    if let FileOp::Delete { paths, permanent: false } = &op {
        checked_paths(paths)?;
        if paths.iter().any(|p| !fixed_drive(p)) {
            return Err("Recycle Bin is only used for local fixed drives".into());
        }
    }
    if let FileOp::NewFolder { folder, base } = &op {
        return new_folder(folder, base, flags);
    }
    let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| format!("Cannot create file operation: {e}"))?;
    operation.SetOperationFlags(flags).map_err(|e| e.to_string())?;
    operation.SetOwnerWindow(HWND::default()).map_err(|e| e.to_string())?;
    let none = None::<&IFileOperationProgressSink>;
    let mut created = None;
    match &op {
        FileOp::Copy { sources, destination } | FileOp::Move { sources, destination } => {
            checked_paths(sources)?;
            if !destination.is_absolute() {
                return Err("The destination must be a full path".into());
            }
            let is_move = matches!(op, FileOp::Move { .. });
            let dest_item = item(destination)?;
            let mut queued = 0usize;
            for source in sources {
                if is_move && source.parent() == Some(destination.as_path()) {
                    continue;
                }
                if source == destination || destination.starts_with(source) {
                    return Err("A folder cannot be copied or moved into itself".into());
                }
                let src = item(source)?;
                if is_move {
                    operation.MoveItem(&src, &dest_item, PCWSTR::null(), none).map_err(|e| e.to_string())?;
                } else {
                    operation.CopyItem(&src, &dest_item, PCWSTR::null(), none).map_err(|e| e.to_string())?;
                }
                queued += 1;
            }
            if queued == 0 {
                return Ok(OpOutcome::default());
            }
        }
        FileOp::Rename { source, name } => {
            checked_paths(std::slice::from_ref(source))?;
            validate_name(name).map_err(|e| e.to_string())?;
            let parent = source.parent().ok_or("The item has no parent folder")?;
            let target = child(parent, name)?;
            let src = item(source)?;
            // A rename to the existing spelling is a no-op. A case-only spelling change is allowed
            // only by name comparison; an unrelated existing entry is rejected even if both paths
            // resolve to the same target through a symlink or hard link. This fails closed.
            if target != *source {
                let source_name = source.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let only_case = source_name.to_lowercase() == name.to_lowercase();
                match std::fs::symlink_metadata(&target) {
                    Ok(target_meta) if only_case => {
                        let source_meta = std::fs::symlink_metadata(source).map_err(|e| format!("Cannot check {}: {e}", source.display()))?;
                        // Reject symlinks and distinct directory entries that merely share a target
                        // or a case-folded spelling. Re-stat both and require the same final path.
                        let same_entry = !source_meta.file_type().is_symlink()
                            && !target_meta.file_type().is_symlink()
                            && match (std::fs::canonicalize(source), std::fs::canonicalize(&target)) {
                                (Ok(a), Ok(b)) => a == b,
                                _ => false,
                            };
                        if !same_entry {
                            return Err("An item with that name already exists".into());
                        }
                    }
                    Ok(_) => return Err("An item with that name already exists".into()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("Cannot check {}: {e}", target.display())),
                }
            }
            let new_name = wide_nul(name);
            operation.RenameItem(&src, PCWSTR::from_raw(new_name.as_ptr()), none).map_err(|e| e.to_string())?;
            created = Some(target);
        }
        FileOp::Delete { paths, permanent } => {
            checked_paths(paths)?;
            let _ = permanent;
            for path in paths {
                let src = item(path)?;
                operation.DeleteItem(&src, none).map_err(|e| e.to_string())?;
            }
        }
        FileOp::NewFolder { .. } => unreachable!(),
    }
    operation.PerformOperations().map_err(|e| format!("File operation failed: {e}"))?;
    let aborted = operation.GetAnyOperationsAborted().map_err(|e| e.to_string())?;
    if aborted.as_bool() {
        return Err("File operation was cancelled".into());
    }
    Ok(OpOutcome { created })
}

unsafe fn new_folder(folder: &Path, base: &str, flags: FILEOPERATION_FLAGS) -> OpResult {
    if !folder.is_absolute() || !folder.is_dir() {
        return Err("The destination folder is not available".into());
    }
    let (name, candidate) = free_folder_name(folder, base)?;
    let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| format!("Cannot create file operation: {e}"))?;
    operation.SetOperationFlags(flags).map_err(|e| e.to_string())?;
    let parent = item(folder)?;
    let wide = wide_nul(&name);
    operation.NewItem(&parent, FILE_ATTRIBUTE_DIRECTORY.0, PCWSTR::from_raw(wide.as_ptr()), PCWSTR::null(), None::<&IFileOperationProgressSink>).map_err(|e| e.to_string())?;
    operation.PerformOperations().map_err(|e| format!("Could not create the folder: {e}"))?;
    let aborted = operation.GetAnyOperationsAborted().map_err(|e| e.to_string())?;
    if aborted.as_bool() || !candidate.is_dir() {
        return Err("Could not create the folder".into());
    }
    Ok(OpOutcome { created: Some(candidate) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    static TESTID: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn temp() -> Temp {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let base = manifest.parent().unwrap().parent().unwrap().join("target").join("milestone-a-verification").join("fileops-tests");
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = base.join(format!("{}-{}-{}", std::process::id(), stamp, n));
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn run(op: FileOp) -> OpResult {
        let (tx, rx) = channel();
        let id = TESTID.fetch_add(1, Ordering::Relaxed) + 1;
        submit(id, op, move |done| {
            let _ = tx.send(done);
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(20)).unwrap().result
    }

    #[test]
    fn flags_keep_recycle_and_permanent_delete_distinct() {
        let recycle = flags_for(&FileOp::Delete { paths: vec![PathBuf::from(r"C:\x")], permanent: false }).unwrap();
        assert_ne!(recycle.0 & FOF_ALLOWUNDO.0, 0);
        assert_ne!(recycle.0 & FOFX_RECYCLEONDELETE.0, 0);
        assert_eq!(recycle.0 & FOF_NOCONFIRMATION.0, 0, "recycle must not silently fall back to permanent deletion");
        let permanent = flags_for(&FileOp::Delete { paths: vec![PathBuf::from(r"C:\x")], permanent: true }).unwrap();
        assert_eq!(permanent.0 & FOF_ALLOWUNDO.0, 0);
        assert_eq!(permanent.0 & FOFX_RECYCLEONDELETE.0, 0);
        let copy = flags_for(&FileOp::Copy { sources: vec![PathBuf::from(r"C:\x")], destination: PathBuf::from(r"C:\d") }).unwrap();
        assert_ne!(copy.0 & FOF_RENAMEONCOLLISION.0, 0);
    }

    #[test]
    fn worker_copies_renames_moves_and_makes_collision_free_folders() {
        let t = temp();
        let dir = &t.0;
        let src = dir.join("a.txt");
        std::fs::write(&src, b"hello").unwrap();
        let out = dir.join("out");
        std::fs::create_dir(&out).unwrap();

        run(FileOp::Copy { sources: vec![src.clone()], destination: out.clone() }).unwrap();
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello");
        assert!(src.exists());
        // Copying the same item into the same folder must not overwrite or delete the source.
        run(FileOp::Copy { sources: vec![src.clone()], destination: dir.clone() }).unwrap();
        assert!(src.exists());
        let same_folder_files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.path().is_file()).collect();
        assert_eq!(same_folder_files.len(), 2);
        assert!(same_folder_files.iter().all(|e| std::fs::read(e.path()).unwrap() == b"hello"));

        run(FileOp::Rename { source: out.join("a.txt"), name: "moved.txt".into() }).unwrap();
        assert!(out.join("moved.txt").exists());
        run(FileOp::Move { sources: vec![out.join("moved.txt")], destination: dir.clone() }).unwrap();
        assert!(dir.join("moved.txt").exists());
        assert!(!out.join("moved.txt").exists());
        // Moving into the same folder is a no-op, never a duplicate or a delete.
        run(FileOp::Move { sources: vec![dir.join("moved.txt")], destination: dir.clone() }).unwrap();
        assert!(dir.join("moved.txt").exists());

        std::fs::create_dir(dir.join("New folder")).unwrap();
        let made = run(FileOp::NewFolder { folder: dir.clone(), base: "New folder".into() }).unwrap().created.unwrap();
        assert_eq!(made.file_name().unwrap().to_string_lossy(), "New folder (2)");
        assert!(made.is_dir());

        run(FileOp::Delete { paths: vec![made], permanent: true }).unwrap();
        assert!(!dir.join("New folder (2)").exists());
    }

    #[test]
    fn rename_validation_and_existing_target_fail_without_changes() {
        let t = temp();
        let a = t.0.join("a.txt");
        let b = t.0.join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        assert!(run(FileOp::Rename { source: a.clone(), name: "../escape.txt".into() }).is_err());
        assert!(run(FileOp::Rename { source: a.clone(), name: "b.txt".into() }).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"a");
        assert_eq!(std::fs::read(&b).unwrap(), b"b");
    }
    #[test]
    fn worker_allows_case_only_rename_in_isolated_temp_dir() {
        let t = temp();
        let src = t.0.join("case.txt");
        std::fs::write(&src, b"case").unwrap();
        run(FileOp::Rename { source: src, name: "CASE.TXT".into() }).unwrap();
        let names: Vec<String> = std::fs::read_dir(&t.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["CASE.TXT".to_string()]);
    }

    #[test]
    fn worker_rejects_rename_onto_existing_other_item_without_changing_either() {
        let t = temp();
        let a = t.0.join("a.txt");
        let b = t.0.join("b.txt");
        std::fs::write(&a, b"old").unwrap();
        std::fs::write(&b, b"new").unwrap();
        assert!(run(FileOp::Rename { source: a.clone(), name: "b.txt".into() }).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"old");
        assert_eq!(std::fs::read(&b).unwrap(), b"new");
    }
}
