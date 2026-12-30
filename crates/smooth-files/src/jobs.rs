//! Worker threads and typed messages back to the UI thread. No shell jobs are included.

use smooth_platform::{fileops, folder, util, Post};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Clone)]
pub struct Link {
    tx: Sender<Msg>,
    host: isize,
}

impl Link {
    pub fn new(host: isize, tx: Sender<Msg>) -> Self {
        Self { tx, host }
    }

    pub fn send(&self, msg: Msg) {
        let _ = self.try_send(msg);
    }

    /// Queue a message and wake the host. Returns false if the receiver is gone.
    pub fn try_send(&self, msg: Msg) -> bool {
        if self.tx.send(msg).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(util::hwnd(self.host)), crate::win::WAKE, WPARAM(0), LPARAM(0));
            }
            true
        } else {
            false
        }
    }

    pub fn post<T: Send + 'static>(&self, f: fn(T) -> Msg) -> Post<T> {
        let link = self.clone();
        Arc::new(move |v| link.send(f(v)))
    }
}

pub enum Msg {
    Listing { window: u64, id: u64, folder: PathBuf, result: Result<Vec<folder::Row>, folder::ListError> },
    SplitListing { window: u64, id: u64, folder: PathBuf, result: Result<Vec<folder::Row>, folder::ListError> },
    Watch { window: u64, folder: PathBuf, watch: u64 },
    Places { window: u64, places: Vec<folder::Place> },
    DriveSpace { window: u64, values: Vec<(char, Option<smooth_platform::stats::DriveSpace>)> },
    Op(fileops::OpDone, Option<crate::history::HistoryRecord>),
    HistoryDone { id: u64, result: Result<crate::history::ReplayOutcome, smooth_platform::undo::HistoryError> },
    TransferStarted { id: u64, conflicts: Vec<smooth_platform::fastcopy::Conflict> },
    TransferConflict { id: u64, conflict: smooth_platform::fastcopy::Conflict, src_modified: Option<i64>, dst_modified: Option<i64>, reply: Sender<crate::transfer::ConflictAnswer> },
    TransferProgress { id: u64, progress: smooth_platform::fastcopy::TransferProgress },
    TransferDone { id: u64, result: Result<(smooth_platform::fastcopy::TransferReceipt, Option<crate::history::HistoryRecord>), String> },
    DndHover(Option<PathBuf>),
    DndDrop { destination: PathBuf, sources: Vec<PathBuf>, mode: smooth_platform::fastcopy::TransferMode },
    SearchBatch { window: u64, id: u64, batch: smooth_platform::search::SearchBatch },
    SearchDone { window: u64, id: u64, done: smooth_platform::search::SearchDone },
    QuickLookReady { window: u64, id: u64, result: smooth_platform::quicklook::QuickLookResult },
    ThumbnailBatch { window: u64, generation: u64, results: Vec<(PathBuf, Result<Option<smooth_platform::image::Pixels>, String>)> },
    ArchiveListing { window: u64, id: u64, archive: PathBuf, prefix: Vec<String>, result: Result<smooth_platform::archive::ArchiveListing, smooth_platform::archive::ArchiveError> },
    ArchiveDone { window: u64, action: ArchiveDoneKind, result: Result<PathBuf, smooth_platform::archive::ArchiveError> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveDoneKind {
    ExtractHere,
    ExtractFolder,
    Compress,
}

pub fn files_list(link: &Link, window: u64, id: u64, folder: PathBuf, cancel: Arc<std::sync::atomic::AtomicBool>) {
    let link = link.clone();
    util::thread("files-list", move || {
        let result = folder::list(&folder, &cancel);
        link.send(Msg::Listing { window, id, folder, result });
    });
}

pub fn files_split_list(link: &Link, window: u64, id: u64, folder: PathBuf) {
    let link = link.clone();
    util::thread("files-split-list", move || {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = folder::list(&folder, &cancel);
        link.send(Msg::SplitListing { window, id, folder, result });
    });
}

pub fn files_watch(link: &Link, window: u64, folder: PathBuf, watch: u64, stop: Receiver<()>) {
    let link = link.clone();
    util::thread("files-watch", move || {
        let post_link = link.clone();
        let post_folder = folder.clone();
        let Some(handle) = folder::watch(&folder, Arc::new(move |_| post_link.send(Msg::Watch { window, folder: post_folder.clone(), watch }))) else {
            return;
        };
        let _ = stop.recv();
        drop(handle);
    });
}

pub fn files_op(link: &Link, id: u64, op: fileops::FileOp) -> Result<(), String> {
    let post = link.post(|(done, history)| Msg::Op(done, history));
    let op_for_history = op.clone();
    fileops::submit(id, op, move |done| {
        let history = match (&done.result, &op_for_history) {
            (Ok(outcome), fileops::FileOp::Rename { source, .. }) => {
                outcome.created.as_ref().and_then(|to| crate::history::rename_record(source.clone(), to.clone()).ok()).map(crate::history::HistoryRecord::Rename)
            }
            (Ok(outcome), fileops::FileOp::NewFolder { .. }) => {
                outcome.created.as_ref().and_then(|path| crate::history::new_folder_record(path.clone()).ok()).map(crate::history::HistoryRecord::NewFolder)
            }
            _ => None,
        };
        post((done, history));
    })
}

fn modified_secs(path: &std::path::Path) -> Option<i64> {
    let t = std::fs::symlink_metadata(path).ok()?.modified().ok()?;
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

#[allow(dead_code)]
pub fn run_transfer<E: Fn(Msg) + Send + Sync + 'static>(id: u64, request: crate::transfer::TransferRequest, control: Arc<smooth_platform::fastcopy::TransferControl>, emit: E) {
    run_transfer_with_prefs(id, request, crate::transfer::TransferPrefs::default(), control, emit);
}

pub fn run_transfer_with_prefs<E: Fn(Msg) + Send + Sync + 'static>(
    id: u64,
    request: crate::transfer::TransferRequest,
    prefs: crate::transfer::TransferPrefs,
    control: Arc<smooth_platform::fastcopy::TransferControl>,
    emit: E,
) {
    let emit = Arc::new(emit);
    let progress_emit = emit.clone();
    let progress: smooth_platform::fastcopy::ProgressFn = Arc::new(move |p| {
        progress_emit(Msg::TransferProgress { id, progress: p });
    });
    let planned_emit = emit.clone();
    let conflict_emit = emit.clone();
    let conflict_control = control.clone();
    let mode = request.mode;
    let done = crate::transfer::dispatch_interactive_with_prefs(
        request,
        prefs,
        control,
        Some(progress),
        |conflicts| {
            planned_emit(Msg::TransferStarted { id, conflicts });
        },
        move |conflict| {
            if conflict_control.is_cancelled() {
                return Err("cancelled".into());
            }
            let (tx, rx) = std::sync::mpsc::channel();
            conflict_emit(Msg::TransferConflict { id, conflict: conflict.clone(), src_modified: modified_secs(&conflict.src), dst_modified: modified_secs(&conflict.dst), reply: tx });
            loop {
                if conflict_control.is_cancelled() {
                    return Err("cancelled".into());
                }
                match rx.recv_timeout(std::time::Duration::from_millis(40)) {
                    Ok(answer) => return Ok(answer),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("cancelled".into()),
                }
            }
        },
    );
    let result = match done {
        Ok(receipt) => {
            let history = crate::history::HistoryRecord::from_receipt(mode, &receipt);
            Ok((receipt, history))
        }
        Err(err) => Err(err),
    };
    emit(Msg::TransferDone { id, result });
}

pub fn history_replay(link: &Link, id: u64, record: crate::history::HistoryRecord, direction: crate::history::Direction) -> Result<(), String> {
    let link = link.clone();
    std::thread::Builder::new()
        .name("smooth-history".into())
        .spawn(move || {
            let result = crate::history::replay(record, direction);
            link.send(Msg::HistoryDone { id, result });
        })
        .map(|_| ())
        .map_err(|e| format!("Could not start undo worker: {e}"))
}

pub fn files_transfer_with_prefs(
    link: &Link,
    id: u64,
    request: crate::transfer::TransferRequest,
    prefs: crate::transfer::TransferPrefs,
    control: Arc<smooth_platform::fastcopy::TransferControl>,
) -> Result<(), String> {
    let link = link.clone();
    std::thread::Builder::new()
        .name("files-transfer".into())
        .spawn(move || {
            run_transfer_with_prefs(id, request, prefs, control, move |msg| link.send(msg));
        })
        .map(|_| ())
        .map_err(|e| format!("Could not start transfer worker: {e}"))
}

pub fn files_places(link: &Link, window: u64) {
    let link = link.clone();
    util::thread("files-places", move || {
        link.send(Msg::Places { window, places: folder::places() });
    });
}

pub fn files_drive_space(link: &Link, window: u64) {
    let link = link.clone();
    util::thread("files-drive-space", move || {
        let values = smooth_platform::stats::fixed().into_iter().map(|letter| (letter, smooth_platform::stats::space(letter))).collect();
        link.send(Msg::DriveSpace { window, values });
    });
}

pub fn files_search(link: &Link, window: u64, id: u64, opts: smooth_platform::search::SearchOptions, cancel: Arc<std::sync::atomic::AtomicBool>) {
    let link = link.clone();
    util::thread("files-search", move || {
        let batch_link = link.clone();
        let done = smooth_platform::search::search_recursive(&opts, &cancel, move |batch| {
            batch_link.send(Msg::SearchBatch { window, id, batch });
        });
        link.send(Msg::SearchDone { window, id, done });
    });
}

/// Decode one visible Grid batch on a single serialized worker. The caller admits at most one
/// batch per window; cancellation is checked by the platform helper around read and WIC decode.
pub fn files_thumbnail_batch(link: &Link, window: u64, generation: u64, paths: Vec<PathBuf>, cancel: Arc<std::sync::atomic::AtomicBool>) {
    let link = link.clone();
    util::thread("files-thumbs", move || {
        let mut results = Vec::with_capacity(paths.len());
        for path in paths {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let result = smooth_platform::quicklook::thumbnail(&path, 256, &cancel);
            results.push((path, result));
        }
        link.send(Msg::ThumbnailBatch { window, generation, results });
    });
}

pub fn files_quicklook(link: &Link, window: u64, id: u64, path: PathBuf, is_folder: bool, max_dim: u32, cancel: Arc<std::sync::atomic::AtomicBool>) {
    let link = link.clone();
    util::thread("files-quicklook", move || {
        if let Some(result) = smooth_platform::quicklook::load_preview(&path, is_folder, max_dim, &cancel) {
            if !cancel.load(std::sync::atomic::Ordering::Acquire) {
                link.send(Msg::QuickLookReady { window, id, result });
            }
        }
    });
}

pub fn files_archive(link: &Link, window: u64, id: u64, archive: PathBuf, prefix: Vec<String>) {
    let link = link.clone();
    util::thread("files-archive", move || {
        let joined = prefix.join("/");
        let result = smooth_platform::archive::list_zip(&archive, &joined);
        link.send(Msg::ArchiveListing { window, id, archive, prefix, result });
    });
}

pub fn files_extract(link: &Link, window: u64, archive: PathBuf, own_folder: bool) {
    let link = link.clone();
    util::thread("files-extract", move || {
        let result = if own_folder { smooth_platform::archive::extract_to_own_folder(&archive) } else { smooth_platform::archive::extract_here(&archive) };
        let action = if own_folder { ArchiveDoneKind::ExtractFolder } else { ArchiveDoneKind::ExtractHere };
        link.send(Msg::ArchiveDone { window, action, result });
    });
}

pub fn files_compress_zip(link: &Link, window: u64, sources: Vec<PathBuf>, destination: PathBuf) {
    let link = link.clone();
    util::thread("files-compress", move || {
        let result = smooth_platform::archive::compress_to_zip(&sources, &destination);
        link.send(Msg::ArchiveDone { window, action: ArchiveDoneKind::Compress, result });
    });
}
