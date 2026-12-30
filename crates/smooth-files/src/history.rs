//! Live Undo/Redo payloads and guarded replay.
//!
//! `files-core::workspace::UndoStack` owns ordering/cursor. This module stores exact
//! filesystem provenance for entries that are genuinely reversible and performs all
//! validation on a worker thread before mutating anything.

use smooth_core::workspace::{UndoOp, UndoStack};
use smooth_platform::fastcopy::{self, TransferMode, TransferReceipt};
use smooth_platform::undo::{self, DirStamp, FileStamp, HistoryError, PathSnapshot, Stamp};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}

#[derive(Clone, Debug)]
pub struct CopyRecord {
    pub roots: Vec<(PathBuf, PathBuf)>,
    pub sources: Vec<PathSnapshot>,
    pub files: Vec<(PathBuf, FileStamp)>,
    pub dirs: Vec<(PathBuf, DirStamp)>,
}

#[derive(Clone, Debug)]
pub struct MoveRecord {
    pub roots: Vec<(PathBuf, PathBuf)>,
    pub stamps: Vec<PathSnapshot>,
    pub at_destination: bool,
}

#[derive(Clone, Debug)]
pub struct RenameRecord {
    pub from: PathBuf,
    pub to: PathBuf,
    pub stamp: Stamp,
}

#[derive(Clone, Debug)]
pub struct NewFolderRecord {
    pub path: PathBuf,
    pub stamp: Option<DirStamp>,
}

#[derive(Clone, Debug)]
pub enum HistoryRecord {
    Copy(CopyRecord),
    Move(MoveRecord),
    Rename(RenameRecord),
    NewFolder(NewFolderRecord),
}

#[derive(Clone, Debug)]
pub struct ReplayOutcome {
    pub record: HistoryRecord,
    pub affected: Vec<PathBuf>,
}

impl HistoryRecord {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Copy(_) => "Copy",
            Self::Move(_) => "Move",
            Self::Rename(_) => "Rename",
            Self::NewFolder(_) => "New folder",
        }
    }

    pub fn stack_op(&self) -> UndoOp {
        match self {
            Self::Copy(rec) => {
                UndoOp::Copy { sources: rec.roots.iter().map(|(s, _)| s.clone()).collect(), destination: rec.roots.first().and_then(|(_, d)| d.parent()).unwrap_or(Path::new("")).to_path_buf() }
            }
            Self::Move(rec) => {
                UndoOp::Move { sources: rec.roots.iter().map(|(s, _)| s.clone()).collect(), destination: rec.roots.first().and_then(|(_, d)| d.parent()).unwrap_or(Path::new("")).to_path_buf() }
            }
            Self::Rename(rec) => UndoOp::Rename { from: rec.from.clone(), to: rec.to.clone() },
            Self::NewFolder(rec) => UndoOp::NewFolder { path: rec.path.clone() },
        }
    }

    /// Only call after a non-cancelled transfer completed. Returns None whenever the receipt
    /// contains anything that cannot be reversed exactly (replace, skip, fallback, partial).
    pub fn from_receipt(mode: TransferMode, receipt: &TransferReceipt) -> Option<Self> {
        if receipt.cancelled || !receipt.skipped.is_empty() || !receipt.shell_fallback.is_empty() || !receipt.fallback_pairs.is_empty() || !receipt.replaced.is_empty() || receipt.roots.is_empty() {
            return None;
        }
        match mode {
            TransferMode::Copy => copy_from_receipt(receipt).map(Self::Copy),
            TransferMode::Move => move_from_receipt(receipt).map(Self::Move),
        }
    }
}

fn io_err(e: io::Error) -> HistoryError {
    match e.kind() {
        io::ErrorKind::NotFound => HistoryError::Missing,
        _ => HistoryError::Io(e.to_string()),
    }
}

fn plan_err(msg: String) -> HistoryError {
    match msg.as_str() {
        "The item is missing" => HistoryError::Missing,
        "The destination already exists" => HistoryError::DestinationExists,
        "The destination folder is not available" => HistoryError::Missing,
        "Reparse points are not supported by undo" => HistoryError::Unsupported,
        _ => HistoryError::Io(msg),
    }
}

fn execute_err(msg: String) -> HistoryError {
    if msg.eq_ignore_ascii_case("cancelled") || msg.eq_ignore_ascii_case("canceled") {
        HistoryError::Io("The operation was cancelled".into())
    } else {
        plan_err(msg)
    }
}

fn destination_exists_receipt_error(receipt: &TransferReceipt) -> Option<HistoryError> {
    if receipt.cancelled {
        return Some(HistoryError::Io("The operation was cancelled".into()));
    }
    if !receipt.skipped.is_empty() || !receipt.shell_fallback.is_empty() || !receipt.fallback_pairs.is_empty() || !receipt.replaced.is_empty() {
        return Some(HistoryError::Io("The file operation did not complete cleanly".into()));
    }
    None
}

type FileList = Vec<(PathBuf, FileStamp)>;
type DirList = Vec<(PathBuf, DirStamp)>;

fn capture_created(receipt: &TransferReceipt) -> Result<(FileList, DirList), HistoryError> {
    let mut files = Vec::new();
    for (_, dst) in &receipt.created {
        match undo::capture(dst)? {
            Stamp::File(stamp) => files.push((dst.clone(), stamp)),
            Stamp::Dir(_) => return Err(HistoryError::Io("Unexpected directory in file receipt".into())),
        }
    }
    let mut dirs = Vec::new();
    for dst in &receipt.created_dirs {
        match undo::capture(dst)? {
            Stamp::Dir(stamp) => dirs.push((dst.clone(), stamp)),
            Stamp::File(_) => return Err(HistoryError::Io("Unexpected file in directory receipt".into())),
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((files, dirs))
}

fn roots_covered_by_copy(roots: &[(PathBuf, PathBuf)], files: &[(PathBuf, FileStamp)], dirs: &[(PathBuf, DirStamp)]) -> bool {
    for (src, dst) in roots {
        let is_dir = std::fs::symlink_metadata(src).is_ok_and(|m| m.is_dir());
        if is_dir {
            if !dirs.iter().any(|(p, _)| p == dst) {
                return false;
            }
        } else if !files.iter().any(|(p, _)| p == dst) {
            return false;
        }
    }
    true
}

fn copy_from_receipt(receipt: &TransferReceipt) -> Option<CopyRecord> {
    let roots = receipt.roots.clone();
    let mut sources = Vec::new();
    for (src, dst) in &roots {
        if std::fs::symlink_metadata(src).is_err() || std::fs::symlink_metadata(dst).is_err() {
            return None;
        }
        sources.push(undo::capture_path(src).ok()?);
    }
    let (files, dirs) = capture_created(receipt).ok()?;
    if !roots_covered_by_copy(&roots, &files, &dirs) {
        return None;
    }
    // Containment: every prospective deletion target must live under a resolved root.
    let root_covers = |root_dst: &Path, is_dir: bool, path: &Path| if is_dir { path.starts_with(root_dst) } else { path == root_dst };
    for (path, _) in &files {
        if !roots.iter().zip(&sources).any(|((_, dst), snap)| root_covers(dst, matches!(snap, PathSnapshot::Tree { .. }), path)) {
            return None;
        }
    }
    for (path, _) in &dirs {
        if !roots.iter().zip(&sources).any(|((_, dst), snap)| matches!(snap, PathSnapshot::Tree { .. }) && path.starts_with(dst)) {
            return None;
        }
    }
    // Source/destination content must agree for every created file before the copy is undoable.
    for (src_path, dst_path) in &receipt.created {
        let (_, dest_stamp) = files.iter().find(|(path, _)| path == dst_path)?;
        let mut matched = false;
        for ((root_src, root_dst), snapshot) in roots.iter().zip(&sources) {
            match snapshot {
                PathSnapshot::Leaf(Stamp::File(src_stamp)) => {
                    if src_path == root_src && dst_path == root_dst {
                        if src_stamp.len != dest_stamp.len || src_stamp.digest != dest_stamp.digest {
                            return None;
                        }
                        matched = true;
                        break;
                    }
                }
                PathSnapshot::Tree { entries, .. } => {
                    let (Ok(src_rel), Ok(dst_rel)) = (src_path.strip_prefix(root_src), dst_path.strip_prefix(root_dst)) else {
                        continue;
                    };
                    if src_rel != dst_rel {
                        continue;
                    }
                    match entries.iter().find(|(rel, _)| rel == src_rel) {
                        Some((_, Stamp::File(src_stamp))) => {
                            if src_stamp.len != dest_stamp.len || src_stamp.digest != dest_stamp.digest {
                                return None;
                            }
                            matched = true;
                            break;
                        }
                        Some(_) => return None,
                        None => continue,
                    }
                }
                PathSnapshot::Leaf(Stamp::Dir(_)) => {}
            }
        }
        if !matched {
            return None;
        }
    }
    Some(CopyRecord { roots, sources, files, dirs })
}

fn move_from_receipt(receipt: &TransferReceipt) -> Option<MoveRecord> {
    let roots = receipt.roots.clone();
    if roots.is_empty() {
        return None;
    }
    let mut stamps = Vec::new();
    for (src, dst) in &roots {
        if std::fs::symlink_metadata(src).is_ok() || std::fs::symlink_metadata(dst).is_err() {
            return None;
        }
        stamps.push(undo::capture_path(dst).ok()?);
    }
    // Planned roots are not evidence: every completed move must line up with the recorded roots.
    for (index, (src, dst)) in roots.iter().enumerate() {
        for (moved_src, moved_dst) in &receipt.moved {
            let covered = roots.iter().enumerate().any(|(j, (root_src, root_dst))| {
                if matches!(stamps[j], PathSnapshot::Leaf(_)) {
                    moved_src == root_src && moved_dst == root_dst
                } else {
                    moved_src.starts_with(root_src) && moved_dst.starts_with(root_dst)
                }
            });
            if !covered {
                return None;
            }
        }
        if matches!(stamps[index], PathSnapshot::Leaf(_)) {
            if !receipt.moved.iter().any(|(moved_src, moved_dst)| moved_src == src && moved_dst == dst) {
                return None;
            }
        } else {
            let exact = receipt.moved.iter().any(|(moved_src, moved_dst)| moved_src == src && moved_dst == dst);
            let under = receipt.moved.iter().any(|(_, moved_dst)| moved_dst.starts_with(dst));
            let made_dir = receipt.created_dirs.iter().any(|created| created == dst);
            if !(exact || under || made_dir) {
                return None;
            }
        }
    }
    Some(MoveRecord { roots, stamps, at_destination: true })
}

pub fn rename_record(from: PathBuf, to: PathBuf) -> Result<RenameRecord, HistoryError> {
    let stamp = undo::capture(&to)?;
    Ok(RenameRecord { from, to, stamp })
}

pub fn new_folder_record(path: PathBuf) -> Result<NewFolderRecord, HistoryError> {
    let stamp = undo::capture(&path)?;
    match stamp {
        Stamp::Dir(stamp) => Ok(NewFolderRecord { path, stamp: Some(stamp) }),
        Stamp::File(_) => Err(HistoryError::Unsupported),
    }
}

fn add_parent(set: &mut BTreeSet<PathBuf>, path: &Path) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            set.insert(parent.to_path_buf());
        }
    }
}

fn affected_of(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    for p in paths {
        add_parent(&mut set, &p);
    }
    set.into_iter().collect()
}

fn ensure_absent(path: &Path) -> Result<(), HistoryError> {
    undo::ensure_absent(path)
}

fn replay_transfer(pairs: &[(PathBuf, PathBuf)], mode: TransferMode) -> Result<TransferReceipt, HistoryError> {
    let plan = fastcopy::plan_exact_pairs(pairs, mode).map_err(plan_err)?;
    let receipt = fastcopy::execute(&plan, &fastcopy::TransferOptions::default()).map_err(execute_err)?;
    if let Some(err) = destination_exists_receipt_error(&receipt) {
        return Err(err);
    }
    for (src, dst) in pairs {
        if std::fs::symlink_metadata(dst).is_err() {
            return Err(HistoryError::Io("The file operation did not complete cleanly".into()));
        }
        if mode == TransferMode::Move && std::fs::symlink_metadata(src).is_ok() {
            return Err(HistoryError::Io("The file operation did not complete cleanly".into()));
        }
    }
    Ok(receipt)
}

fn undo_copy(mut rec: CopyRecord) -> Result<ReplayOutcome, HistoryError> {
    // Preflight: every directory may contain only descendants that this copy created.
    let file_paths: HashSet<&Path> = rec.files.iter().map(|(p, _)| p.as_path()).collect();
    let dir_paths: HashSet<&Path> = rec.dirs.iter().map(|(p, _)| p.as_path()).collect();
    for (dir, _) in &rec.dirs {
        let rd = std::fs::read_dir(dir).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => HistoryError::Missing,
            _ => io_err(e),
        })?;
        for entry in rd {
            let entry = entry.map_err(io_err)?;
            let path = entry.path();
            if !file_paths.contains(path.as_path()) && !dir_paths.contains(path.as_path()) {
                return Err(HistoryError::NotEmpty);
            }
        }
    }
    // Preflight: all recorded files and directories still match their snapshots.
    for (path, stamp) in &rec.files {
        undo::verify(path, &Stamp::File(*stamp))?;
    }
    for (path, stamp) in &rec.dirs {
        undo::verify(path, &Stamp::Dir(*stamp))?;
    }
    let mut affected = BTreeSet::new();
    for (path, stamp) in &rec.files {
        undo::remove_file_verified(path, stamp)?;
        add_parent(&mut affected, path);
    }
    let mut dirs = rec.dirs.clone();
    dirs.sort_by_key(|(p, _)| std::cmp::Reverse(p.components().count()));
    for (path, stamp) in &dirs {
        // Child deletions changed parent mtimes; identity + emptiness are checked under a handle.
        undo::remove_empty_dir_verified(path, stamp, false)?;
        add_parent(&mut affected, path);
    }
    for (src, dst) in &rec.roots {
        let _ = src;
        add_parent(&mut affected, dst);
    }
    rec.files.clear();
    rec.dirs.clear();
    Ok(ReplayOutcome { record: HistoryRecord::Copy(rec), affected: affected.into_iter().collect() })
}

fn redo_copy(mut rec: CopyRecord) -> Result<ReplayOutcome, HistoryError> {
    for (i, (src, _dst)) in rec.roots.iter().enumerate() {
        undo::verify_path(src, &rec.sources[i])?;
    }
    for (_, dst) in &rec.roots {
        ensure_absent(dst)?;
    }
    let receipt = replay_transfer(&rec.roots, TransferMode::Copy)?;
    let (files, dirs) = capture_created(&receipt)?;
    if !roots_covered_by_copy(&rec.roots, &files, &dirs) {
        return Err(HistoryError::Io("The file operation did not complete cleanly".into()));
    }
    let mut affected = BTreeSet::new();
    for (_, dst) in &rec.roots {
        add_parent(&mut affected, dst);
    }
    for (path, _) in files.iter().chain(rec.files.iter()) {
        add_parent(&mut affected, path);
    }
    for (path, _) in dirs.iter() {
        add_parent(&mut affected, path);
    }
    rec.files = files;
    rec.dirs = dirs;
    Ok(ReplayOutcome { record: HistoryRecord::Copy(rec), affected: affected.into_iter().collect() })
}

fn move_replay(mut rec: MoveRecord, direction: Direction) -> Result<ReplayOutcome, HistoryError> {
    if rec.roots.len() != rec.stamps.len() {
        return Err(HistoryError::Unsupported);
    }
    let undo = direction == Direction::Undo;
    if undo == rec.at_destination {
        // Undo is only valid at destination; Redo only after undo.
    } else {
        return Err(HistoryError::Unsupported);
    }
    let mut pairs = Vec::with_capacity(rec.roots.len());
    for (i, (src, dst)) in rec.roots.iter().enumerate() {
        let (current, target) = if rec.at_destination { (dst, src) } else { (src, dst) };
        undo::verify_path(current, &rec.stamps[i])?;
        ensure_absent(target)?;
        pairs.push((current.clone(), target.clone()));
    }
    replay_transfer(&pairs, TransferMode::Move)?;
    let mut stamps = Vec::with_capacity(pairs.len());
    for (_current, target) in &pairs {
        stamps.push(undo::capture_path(target)?);
    }
    let mut affected = BTreeSet::new();
    for (current, target) in &pairs {
        add_parent(&mut affected, current);
        add_parent(&mut affected, target);
    }
    rec.stamps = stamps;
    rec.at_destination = !rec.at_destination;
    Ok(ReplayOutcome { record: HistoryRecord::Move(rec), affected: affected.into_iter().collect() })
}

fn rename_replay(mut rec: RenameRecord, direction: Direction) -> Result<ReplayOutcome, HistoryError> {
    let (from, to) = match direction {
        Direction::Undo => (rec.to.clone(), rec.from.clone()),
        Direction::Redo => (rec.from.clone(), rec.to.clone()),
    };
    undo::rename_verified(&from, &to, &rec.stamp)?;
    rec.stamp = undo::capture(&to)?;
    let affected = affected_of([from, to]);
    Ok(ReplayOutcome { record: HistoryRecord::Rename(rec), affected })
}

fn new_folder_replay(mut rec: NewFolderRecord, direction: Direction) -> Result<ReplayOutcome, HistoryError> {
    let affected = affected_of([rec.path.clone()]);
    match direction {
        Direction::Undo => {
            let Some(stamp) = rec.stamp else { return Err(HistoryError::Unsupported) };
            let mut entries = std::fs::read_dir(&rec.path).map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => HistoryError::Missing,
                _ => io_err(e),
            })?;
            if entries.next().is_some() {
                return Err(HistoryError::NotEmpty);
            }
            // Identity + emptiness; timestamp drift from a later undone copy is allowed.
            undo::remove_empty_dir_verified(&rec.path, &stamp, false)?;
            rec.stamp = None;
        }
        Direction::Redo => {
            ensure_absent(&rec.path)?;
            undo::create_dir_exact(&rec.path)?;
            match undo::capture(&rec.path)? {
                Stamp::Dir(stamp) => rec.stamp = Some(stamp),
                Stamp::File(_) => return Err(HistoryError::Unsupported),
            }
        }
    }
    Ok(ReplayOutcome { record: HistoryRecord::NewFolder(rec), affected })
}

pub fn replay(record: HistoryRecord, direction: Direction) -> Result<ReplayOutcome, HistoryError> {
    match record {
        HistoryRecord::Copy(rec) => match direction {
            Direction::Undo => undo_copy(rec),
            Direction::Redo => redo_copy(rec),
        },
        HistoryRecord::Move(rec) => move_replay(rec, direction),
        HistoryRecord::Rename(rec) => rename_replay(rec, direction),
        HistoryRecord::NewFolder(rec) => new_folder_replay(rec, direction),
    }
}

/// Stack + payload store. The workspace cursor advances only after a successful replay.
#[derive(Default)]
pub struct HistoryStore {
    stack: UndoStack,
    records: HashMap<u64, HistoryRecord>,
}

impl HistoryStore {
    pub fn new() -> Self {
        Self { stack: UndoStack::default(), records: HashMap::new() }
    }
    pub fn can_undo(&self) -> bool {
        self.stack.can_undo()
    }
    pub fn can_redo(&self) -> bool {
        self.stack.can_redo()
    }
    #[cfg(test)]
    pub fn undo_depth(&self) -> usize {
        self.stack.undo_depth()
    }
    #[cfg(test)]
    pub fn redo_depth(&self) -> usize {
        self.stack.redo_depth()
    }
    fn prune(&mut self) {
        let ids: HashSet<u64> = self.stack.entries().iter().map(|e| e.id).collect();
        self.records.retain(|id, _| ids.contains(id));
    }
    pub fn record(&mut self, record: HistoryRecord) -> u64 {
        let id = self.stack.record(record.label(), record.stack_op());
        self.records.insert(id, record);
        self.prune();
        id
    }
    /// New successful mutation that cannot itself be reversed: drop the stale redo branch.
    pub fn invalidate_redo(&mut self) {
        self.stack.invalidate_redo();
        self.prune();
    }
    pub fn peek_undo(&self) -> Option<(u64, &'static str, HistoryRecord)> {
        let entry = self.stack.peek_undo()?;
        Some((entry.id, entry.label, self.records.get(&entry.id)?.clone()))
    }
    pub fn peek_redo(&self) -> Option<(u64, &'static str, HistoryRecord)> {
        let entry = self.stack.peek_redo()?;
        Some((entry.id, entry.label, self.records.get(&entry.id)?.clone()))
    }
    pub fn commit_undo(&mut self, entry_id: u64, updated: HistoryRecord) -> Option<&'static str> {
        if self.stack.peek_undo().is_none_or(|e| e.id != entry_id) {
            return None;
        }
        let label = self.stack.commit_undo()?.label;
        self.records.insert(entry_id, updated);
        self.prune();
        Some(label)
    }
    pub fn commit_redo(&mut self, entry_id: u64, updated: HistoryRecord) -> Option<&'static str> {
        if self.stack.peek_redo().is_none_or(|e| e.id != entry_id) {
            return None;
        }
        let label = self.stack.commit_redo()?.label;
        self.records.insert(entry_id, updated);
        self.prune();
        Some(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::{dispatch, ConflictAnswer, TransferRequest};
    use smooth_platform::fastcopy::{ConflictChoice, TransferControl, TransferMode};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn base() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("target").join("v02-phase2-verification").join("undo").join("tests")
    }

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let base = base();
            if self.0.starts_with(&base) && self.0 != base {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
    fn fixture() -> Fixture {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = base().join(format!("{}-{}-{}", std::process::id(), t, n));
        std::fs::create_dir_all(&dir).unwrap();
        Fixture(dir)
    }
    fn write(path: &Path, bytes: &[u8]) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }
    fn copy(sources: &[PathBuf], dest: &Path) -> TransferReceipt {
        let req = TransferRequest { mode: TransferMode::Copy, sources: sources.to_vec(), destination: dest.to_path_buf() };
        dispatch(req, Arc::new(TransferControl::new()), None, |_| {}).unwrap()
    }
    fn copy_with(sources: &[PathBuf], dest: &Path, choice: ConflictChoice) -> TransferReceipt {
        let req = TransferRequest { mode: TransferMode::Copy, sources: sources.to_vec(), destination: dest.to_path_buf() };
        dispatch_interactive_test(req, choice).unwrap()
    }
    fn dispatch_interactive_test(req: TransferRequest, choice: ConflictChoice) -> Result<TransferReceipt, String> {
        crate::transfer::dispatch_interactive(req, Arc::new(TransferControl::new()), None, |_| {}, move |_| Ok(ConflictAnswer { choice, apply_to_all: false, cancel: false }))
    }
    fn move_with(sources: &[PathBuf], dest: &Path, choice: ConflictChoice) -> TransferReceipt {
        let req = TransferRequest { mode: TransferMode::Move, sources: sources.to_vec(), destination: dest.to_path_buf() };
        dispatch_interactive_test(req, choice).unwrap()
    }

    #[test]
    fn copy_undo_redo_restores_exact_files() {
        let t = fixture();
        write(&t.0.join("src/a.txt"), b"alpha");
        write(&t.0.join("src/b.txt"), b"beta");
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let receipt = copy(&[t.0.join("src/a.txt"), t.0.join("src/b.txt")], &dest);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).expect("copy must be undoable");
        let undone = replay(record, Direction::Undo).unwrap();
        assert!(!dest.join("a.txt").exists());
        assert!(!dest.join("b.txt").exists());
        assert_eq!(std::fs::read(t.0.join("src/a.txt")).unwrap(), b"alpha");
        assert!(undone.affected.contains(&dest));
        let redone = replay(undone.record, Direction::Redo).unwrap();
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(dest.join("b.txt")).unwrap(), b"beta");
        let _ = redone;
    }

    #[test]
    fn copy_keep_both_renamed_destination_is_removed_without_touching_original() {
        let t = fixture();
        let dest = t.0.join("dest");
        write(&dest.join("a.txt"), b"old");
        let src = t.0.join("src/a.txt");
        write(&src, b"new");
        let receipt = copy_with(std::slice::from_ref(&src), &dest, ConflictChoice::KeepBoth);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).expect("keep-both copy must be undoable");
        let undone = replay(record, Direction::Undo).unwrap();
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"old");
        assert!(!dest.join("a (2).txt").exists());
        let _ = replay(undone.record, Direction::Redo).unwrap();
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(dest.join("a (2).txt")).unwrap(), b"new");
    }

    #[test]
    fn copy_undo_refuses_modified_file_before_deleting_any() {
        let t = fixture();
        let dest = t.0.join("dest");
        write(&t.0.join("src/a.txt"), b"alpha");
        write(&t.0.join("src/b.txt"), b"bbbb1");
        std::fs::create_dir(&dest).unwrap();
        let receipt = copy(&[t.0.join("src/a.txt"), t.0.join("src/b.txt")], &dest);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).unwrap();
        // Same length change; content digest must reject it.
        std::fs::write(dest.join("b.txt"), b"bbbb2").unwrap();
        assert!(matches!(replay(record, Direction::Undo), Err(HistoryError::Modified)));
        assert!(dest.join("a.txt").exists(), "preflight must not delete the first file");
        assert!(dest.join("b.txt").exists());
    }

    #[test]
    fn copy_undo_refuses_missing_or_substituted_destination() {
        let t = fixture();
        let dest = t.0.join("dest");
        write(&t.0.join("src/a.txt"), b"alpha");
        std::fs::create_dir(&dest).unwrap();
        let receipt = copy(&[t.0.join("src/a.txt")], &dest);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).unwrap();
        std::fs::remove_file(dest.join("a.txt")).unwrap();
        assert!(matches!(replay(record, Direction::Undo), Err(HistoryError::Missing)));
        let receipt = copy(&[t.0.join("src/a.txt")], &dest);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).unwrap();
        std::fs::remove_file(dest.join("a.txt")).unwrap();
        write(&dest.join("a.txt"), b"alpha");
        assert!(matches!(replay(record, Direction::Undo), Err(HistoryError::Modified)));
        assert!(dest.join("a.txt").exists());
    }

    #[test]
    fn copy_redo_refuses_collision_and_changed_source() {
        let t = fixture();
        let dest = t.0.join("dest");
        let src = t.0.join("src/a.txt");
        write(&src, b"one");
        std::fs::create_dir(&dest).unwrap();
        let receipt = copy(std::slice::from_ref(&src), &dest);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).unwrap();
        let undone = replay(record, Direction::Undo).unwrap();
        write(&dest.join("a.txt"), b"other");
        assert!(matches!(replay(undone.record.clone(), Direction::Redo), Err(HistoryError::DestinationExists)));
        std::fs::remove_file(dest.join("a.txt")).unwrap();
        write(&src, b"two");
        assert!(matches!(replay(undone.record, Direction::Redo), Err(HistoryError::Modified)));
        assert!(!dest.join("a.txt").exists());
    }

    #[test]
    fn move_undo_redo_returns_files_to_original_parents() {
        let t = fixture();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let one = t.0.join("one/x.txt");
        let two = t.0.join("two/y.txt");
        write(&one, b"one");
        write(&two, b"two");
        let receipt = move_with(&[one.clone(), two.clone()], &dest, ConflictChoice::KeepBoth);
        let record = HistoryRecord::from_receipt(TransferMode::Move, &receipt).expect("move must be undoable");
        assert!(!one.exists() && !two.exists());
        let undone = replay(record, Direction::Undo).unwrap();
        assert_eq!(std::fs::read(&one).unwrap(), b"one");
        assert_eq!(std::fs::read(&two).unwrap(), b"two");
        assert!(!dest.join("x.txt").exists());
        let _ = replay(undone.record, Direction::Redo).unwrap();
        assert!(!one.exists() && !two.exists());
        assert_eq!(std::fs::read(dest.join("x.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(dest.join("y.txt")).unwrap(), b"two");
    }

    #[test]
    fn move_keep_both_undo_restores_source_and_preserves_original_destination() {
        let t = fixture();
        let dest = t.0.join("dest");
        write(&dest.join("a.txt"), b"old");
        let src = t.0.join("src/a.txt");
        write(&src, b"new");
        let receipt = move_with(std::slice::from_ref(&src), &dest, ConflictChoice::KeepBoth);
        let record = HistoryRecord::from_receipt(TransferMode::Move, &receipt).unwrap();
        let undone = replay(record, Direction::Undo).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), b"new");
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"old");
        assert!(!dest.join("a (2).txt").exists());
        let _ = replay(undone.record, Direction::Redo).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(dest.join("a (2).txt")).unwrap(), b"new");
    }

    #[test]
    fn rename_undo_redo_and_collision_refusal() {
        let t = fixture();
        let old = t.0.join("old.txt");
        let new = t.0.join("new.txt");
        write(&old, b"content");
        std::fs::rename(&old, &new).unwrap();
        let record = HistoryRecord::Rename(rename_record(old.clone(), new.clone()).unwrap());
        let undone = replay(record, Direction::Undo).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"content");
        assert!(!new.exists());
        let redone = replay(undone.record, Direction::Redo).unwrap();
        assert_eq!(std::fs::read(&new).unwrap(), b"content");
        let undone_again = replay(redone.record, Direction::Undo).unwrap();
        // Pending redo target is `new`; occupy it externally.
        write(&new, b"collision");
        assert!(matches!(replay(undone_again.record, Direction::Redo), Err(HistoryError::DestinationExists)));
        assert_eq!(std::fs::read(&new).unwrap(), b"collision");
        assert_eq!(std::fs::read(&old).unwrap(), b"content");
    }

    #[test]
    fn new_folder_undo_redo_and_non_empty_refusal() {
        let t = fixture();
        let folder = t.0.join("created");
        std::fs::create_dir(&folder).unwrap();
        let record = HistoryRecord::NewFolder(new_folder_record(folder.clone()).unwrap());
        let undone = replay(record, Direction::Undo).unwrap();
        assert!(!folder.exists());
        let redone = replay(undone.record, Direction::Redo).unwrap();
        assert!(folder.is_dir());
        let undone_again = replay(redone.record, Direction::Undo).unwrap();
        assert!(!folder.exists());
        let redone_again = replay(undone_again.record, Direction::Redo).unwrap();
        write(&folder.join("keep.txt"), b"x");
        assert!(matches!(replay(redone_again.record, Direction::Undo), Err(HistoryError::NotEmpty)));
        assert!(folder.join("keep.txt").exists());
    }

    #[test]
    fn copy_directory_undo_redo_and_external_addition_refusal() {
        let t = fixture();
        let src = t.0.join("tree");
        write(&src.join("sub/file.txt"), b"data");
        std::fs::create_dir_all(src.join("empty")).unwrap();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let receipt = copy(std::slice::from_ref(&src), &dest);
        let record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).expect("dir copy must be undoable");
        let undone = replay(record, Direction::Undo).unwrap();
        assert!(!dest.join("tree").exists());
        let redone = replay(undone.record, Direction::Redo).unwrap();
        assert_eq!(std::fs::read(dest.join("tree/sub/file.txt")).unwrap(), b"data");
        assert!(dest.join("tree/empty").is_dir());
        let undone_again = replay(redone.record.clone(), Direction::Undo).unwrap();
        assert!(!dest.join("tree").exists());
        let redone_again = replay(undone_again.record, Direction::Redo).unwrap();
        write(&dest.join("tree/external.txt"), b"keep");
        assert!(matches!(replay(redone_again.record, Direction::Undo), Err(HistoryError::NotEmpty)));
        assert!(dest.join("tree/sub/file.txt").exists());
        assert!(dest.join("tree/external.txt").exists());
    }

    #[test]
    fn replace_receipt_is_not_treated_as_undoable_copy() {
        let t = fixture();
        let dest = t.0.join("dest");
        write(&dest.join("a.txt"), b"old");
        let src = t.0.join("src/a.txt");
        write(&src, b"new");
        let receipt = copy_with(&[src], &dest, ConflictChoice::Replace);
        assert!(!receipt.replaced.is_empty());
        assert!(HistoryRecord::from_receipt(TransferMode::Copy, &receipt).is_none());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"new");
    }

    #[test]
    fn history_store_cursor_only_moves_on_commit_and_new_record_clears_redo() {
        let t = fixture();
        let path = t.0.join("folder");
        std::fs::create_dir(&path).unwrap();
        let rec = HistoryRecord::NewFolder(new_folder_record(path).unwrap());
        let mut store = HistoryStore::new();
        let id = store.record(rec);
        assert!(store.can_undo() && !store.can_redo());
        assert_eq!(store.undo_depth(), 1);
        let (peek_id, label, payload) = store.peek_undo().unwrap();
        assert_eq!((peek_id, label), (id, "New folder"));
        // Simulate a failed replay: cursor stays put.
        assert!(store.peek_undo().is_some());
        assert!(!store.can_redo());
        let outcome = replay(payload, Direction::Undo).unwrap();
        let label = store.commit_undo(id, outcome.record).unwrap();
        assert_eq!(label, "New folder");
        assert!(!store.can_undo() && store.can_redo());
        let (rid, _, rpayload) = store.peek_redo().unwrap();
        assert_eq!(rid, id);
        let outcome = replay(rpayload, Direction::Redo).unwrap();
        store.commit_redo(rid, outcome.record).unwrap();
        assert!(store.can_undo() && !store.can_redo());
        assert!(store.commit_undo(999, HistoryRecord::NewFolder(NewFolderRecord { path: PathBuf::from("x"), stamp: None })).is_none());
        assert!(store.can_undo(), "wrong entry id must not move the cursor");
        // Undo, then record a new mutation: redo branch is dropped and payload pruned.
        let (id, _, payload) = store.peek_undo().unwrap();
        let outcome = replay(payload, Direction::Undo).unwrap();
        store.commit_undo(id, outcome.record).unwrap();
        assert!(store.can_redo());
        let other = HistoryRecord::NewFolder(NewFolderRecord { path: PathBuf::from("other"), stamp: None });
        store.record(other);
        assert!(!store.can_redo());
        assert_eq!(store.redo_depth(), 0);
    }

    #[test]
    fn copy_rejects_destination_modified_before_record() {
        let t = fixture();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("src/a.txt");
        write(&src, b"alpha");
        let receipt = copy(&[src], &dest);
        write(&dest.join("a.txt"), b"alphx");
        assert!(HistoryRecord::from_receipt(TransferMode::Copy, &receipt).is_none());
    }

    #[test]
    fn forged_copy_receipt_cannot_touch_unrelated_sibling() {
        let t = fixture();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("src/a.txt");
        write(&src, b"alpha");
        let sibling = t.0.join("keep.txt");
        write(&sibling, b"keep");
        let receipt = copy(&[src], &dest);
        let mut forged = receipt.clone();
        forged.created.push((sibling.clone(), sibling.clone()));
        assert!(HistoryRecord::from_receipt(TransferMode::Copy, &forged).is_none());
        assert_eq!(std::fs::read(&sibling).unwrap(), b"keep");
    }

    #[test]
    fn move_undo_refuses_changed_destination_and_occupied_source() {
        let t = fixture();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("src/a.txt");
        write(&src, b"one");
        let receipt = move_with(std::slice::from_ref(&src), &dest, ConflictChoice::KeepBoth);
        let record = HistoryRecord::from_receipt(TransferMode::Move, &receipt).unwrap();
        write(&dest.join("a.txt"), b"two");
        assert!(matches!(replay(record, Direction::Undo), Err(HistoryError::Modified)));
        assert!(!src.exists());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"two");

        let dest2 = t.0.join("dest2");
        std::fs::create_dir(&dest2).unwrap();
        let src2 = t.0.join("src/b.txt");
        write(&src2, b"bee");
        let receipt = move_with(std::slice::from_ref(&src2), &dest2, ConflictChoice::KeepBoth);
        let record = HistoryRecord::from_receipt(TransferMode::Move, &receipt).unwrap();
        write(&src2, b"occupied");
        assert!(matches!(replay(record, Direction::Undo), Err(HistoryError::DestinationExists)));
        assert_eq!(std::fs::read(&src2).unwrap(), b"occupied");
        assert_eq!(std::fs::read(dest2.join("b.txt")).unwrap(), b"bee");
    }

    #[test]
    fn move_directory_undo_redo_roundtrip() {
        let t = fixture();
        let src = t.0.join("tree");
        write(&src.join("sub/file.txt"), b"data");
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let receipt = move_with(std::slice::from_ref(&src), &dest, ConflictChoice::KeepBoth);
        let record = HistoryRecord::from_receipt(TransferMode::Move, &receipt).expect("directory move must be undoable");
        let undone = replay(record, Direction::Undo).unwrap();
        assert_eq!(std::fs::read(src.join("sub/file.txt")).unwrap(), b"data");
        assert!(!dest.join("tree").exists());
        let _ = replay(undone.record, Direction::Redo).unwrap();
        assert_eq!(std::fs::read(dest.join("tree/sub/file.txt")).unwrap(), b"data");
        assert!(!src.exists());
    }

    #[test]
    fn new_folder_copy_undo_chain_removes_now_empty_folder() {
        let t = fixture();
        let folder = t.0.join("created");
        std::fs::create_dir(&folder).unwrap();
        let folder_record = HistoryRecord::NewFolder(new_folder_record(folder.clone()).unwrap());
        let src = t.0.join("src/a.txt");
        write(&src, b"alpha");
        let receipt = copy(std::slice::from_ref(&src), &folder);
        let copy_record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).unwrap();
        let undone_copy = replay(copy_record, Direction::Undo).unwrap();
        assert!(!folder.join("a.txt").exists());
        let _ = replay(folder_record, Direction::Undo).unwrap();
        assert!(!folder.exists());
        assert_eq!(std::fs::read(&src).unwrap(), b"alpha");
        let _ = undone_copy;
    }

    #[test]
    fn copy_rename_undo_chain_preserves_identity_until_removal() {
        let t = fixture();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("src/a.txt");
        write(&src, b"alpha");
        let receipt = copy(std::slice::from_ref(&src), &dest);
        let copy_record = HistoryRecord::from_receipt(TransferMode::Copy, &receipt).unwrap();
        let renamed = dest.join("renamed.txt");
        std::fs::rename(dest.join("a.txt"), &renamed).unwrap();
        let rename_record = HistoryRecord::Rename(rename_record(dest.join("a.txt"), renamed.clone()).unwrap());
        let undo_rename = replay(rename_record, Direction::Undo).unwrap();
        assert!(dest.join("a.txt").exists());
        assert!(!renamed.exists());
        let _ = replay(copy_record, Direction::Undo).unwrap();
        assert!(!dest.join("a.txt").exists());
        assert_eq!(std::fs::read(&src).unwrap(), b"alpha");
        let _ = undo_rename;
    }

    #[test]
    fn undo_strings_exist_once_in_every_translated_locale() {
        let lang = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("files-core/src/lang");
        let keys = [
            "Move",
            "Another file operation is still running",
            "Undone: {}",
            "Redone: {}",
            "Nothing to undo",
            "Nothing to redo",
            "Undo failed: {}",
            "Redo failed: {}",
            "The item is missing",
            "The item was modified",
            "The destination already exists",
            "The folder is not empty",
            "This action can no longer be undone",
            "The file operation failed",
        ];
        let mut translated = 0usize;
        for entry in std::fs::read_dir(&lang).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().and_then(|n| n.to_str()) == Some("en.txt") || path.extension().and_then(|e| e.to_str()) != Some("txt") {
                continue;
            }
            translated += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for key in keys {
                let prefix = format!("{key} = ");
                let hits: Vec<&str> = text.lines().filter(|line| line.starts_with(&prefix)).collect();
                assert_eq!(hits.len(), 1, "{} must contain {key} exactly once", path.display());
                let value = hits[0].strip_prefix(&prefix).unwrap();
                assert_eq!(value.matches("{}").count(), key.matches("{}").count(), "{} placeholder mismatch for {key}", path.display());
            }
            if path.file_name().and_then(|n| n.to_str()) == Some("bn.txt") {
                assert!(text.contains("Undo failed: {} = আগের অবস্থায় ফেরানো যায়নি: {}"));
                assert!(text.contains("Redo failed: {} = আবার করা যায়নি: {}"));
                assert!(text.contains("Move = সরাও"));
            }
        }
        assert_eq!(translated, 39);
    }
}
