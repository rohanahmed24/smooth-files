//! Cancellable async-friendly recursive Win32 deep search (`FindFirstFileExW` with
//! `FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`).
//!
//! Skips reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`) to prevent symlink/junction cycles,
//! skips unreadable directories gracefully, respects `show_hidden`, and streams incremental
//! batches (~30-50 ms) with relative-path subtitles.

use smooth_core::files::search::{deep_match, relative_dir};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
    WIN32_FIND_DATAW,
};

pub const DEFAULT_MAX_RESULTS: usize = 2_000;
pub const DEFAULT_BATCH_INTERVAL: Duration = Duration::from_millis(40);
const MAX_BATCH_SIZE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    pub root: PathBuf,
    pub query: String,
    pub show_hidden: bool,
    pub max_results: usize,
    pub batch_interval: Duration,
}

impl SearchOptions {
    pub fn new(root: PathBuf, query: String, show_hidden: bool) -> Self {
        Self { root, query, show_hidden, max_results: DEFAULT_MAX_RESULTS, batch_interval: DEFAULT_BATCH_INTERVAL }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub name: String,
    pub path: PathBuf,
    pub rel_dir: String,
    pub folder: bool,
    pub hidden: bool,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub score: u32,
    pub positions: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchBatch {
    pub hits: Vec<SearchHit>,
    pub scanned_dirs: u64,
    pub scanned_items: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchDone {
    pub cancelled: bool,
    pub total_hits: usize,
    pub scanned_dirs: u64,
    pub scanned_items: u64,
    pub capped: bool,
}

struct FindGuard(HANDLE);
impl Drop for FindGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

fn wide_z(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn filetime_unix(ft: windows::Win32::Foundation::FILETIME) -> Option<i64> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    (ticks > 0).then(|| (ticks / 10_000_000) as i64 - 11_644_473_600)
}

/// Recursively search `opts.root` in breadth-first order, streaming incremental batches to
/// `on_batch`. Checks `cancel` frequently so query edits / Escape / navigation cancel promptly.
pub fn search_recursive<F: FnMut(SearchBatch)>(opts: &SearchOptions, cancel: &AtomicBool, mut on_batch: F) -> SearchDone {
    let query = opts.query.trim();
    if query.is_empty() {
        return SearchDone { cancelled: false, total_hits: 0, scanned_dirs: 0, scanned_items: 0, capped: false };
    }
    if cancel.load(Ordering::Relaxed) {
        return SearchDone { cancelled: true, total_hits: 0, scanned_dirs: 0, scanned_items: 0, capped: false };
    }

    let max_results = opts.max_results.max(1);
    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    queue.push_back(opts.root.clone());

    let mut pending: Vec<SearchHit> = Vec::with_capacity(MAX_BATCH_SIZE);
    let mut last_flush = Instant::now();
    let mut scanned_dirs = 0u64;
    let mut scanned_items = 0u64;
    let mut total_hits = 0usize;
    let mut capped = false;
    let mut cancelled = false;

    'outer: while let Some(dir) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let pattern = dir.join("*");
        let pattern_wide = wide_z(&pattern);
        let mut data = WIN32_FIND_DATAW::default();
        let Ok(handle) = (unsafe { FindFirstFileExW(PCWSTR(pattern_wide.as_ptr()), FindExInfoBasic, &mut data as *mut _ as _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) }) else {
            // Unreadable or vanished directory: skip gracefully and continue.
            continue;
        };
        let _guard = FindGuard(handle);
        scanned_dirs += 1;

        let mut dir_entries = 0u32;
        loop {
            dir_entries += 1;
            if dir_entries & 63 == 0 && cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break 'outer;
            }
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..len]);
            if name != "." && name != ".." {
                scanned_items += 1;
                let attrs = data.dwFileAttributes;
                let folder = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let hidden = (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0;
                let reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

                if !hidden || opts.show_hidden {
                    let path = dir.join(OsString::from_wide(&data.cFileName[..len]));
                    // Guard against directory symlink/junction cycles: never descend into reparse points.
                    if folder && !reparse {
                        queue.push_back(path.clone());
                    }
                    let rel_dir = relative_dir(&opts.root, &path);
                    if let Some(matched) = deep_match(query, &name, &rel_dir) {
                        let size = (!folder).then_some(((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64);
                        pending.push(SearchHit { name, path, rel_dir, folder, hidden, size, modified: filetime_unix(data.ftLastWriteTime), score: matched.score, positions: matched.positions });
                        total_hits += 1;
                        if total_hits >= max_results {
                            capped = true;
                            break 'outer;
                        }
                    }
                }
            }

            if !pending.is_empty() && (pending.len() >= MAX_BATCH_SIZE || last_flush.elapsed() >= opts.batch_interval) {
                let batch = SearchBatch { hits: std::mem::take(&mut pending), scanned_dirs, scanned_items };
                on_batch(batch);
                last_flush = Instant::now();
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'outer;
                }
            }

            if let Err(err) = unsafe { FindNextFileW(handle, &mut data) } {
                if err.code() != ERROR_NO_MORE_FILES.to_hresult() {
                    // Directory read interrupted mid-stream: skip remainder gracefully.
                }
                break;
            }
        }
    }

    if !cancelled && !pending.is_empty() {
        on_batch(SearchBatch { hits: pending, scanned_dirs, scanned_items });
    }

    SearchDone { cancelled, total_hits, scanned_dirs, scanned_items, capped }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::AtomicU64;
    use windows::Win32::Storage::FileSystem::SetFileAttributesW;

    fn test_root(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let base = manifest.parent().unwrap().parent().unwrap().join("target").join("v03-verification").join("search");
        base.join(format!("{tag}-{}-{seq}", std::process::id()))
    }

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            // Remove any junctions safely before removing tree.
            let _ = remove_junctions_first(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn remove_junctions_first(dir: &Path) -> std::io::Result<()> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = std::fs::symlink_metadata(&p) {
                let is_reparse = meta.file_type().is_symlink() || {
                    use std::os::windows::fs::MetadataExt;
                    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
                };
                if is_reparse {
                    let _ = std::fs::remove_dir(&p);
                } else if meta.is_dir() {
                    let _ = remove_junctions_first(&p);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn recursive_search_finds_nested_unicode_and_respects_hidden_flag() {
        let root = test_root("nested");
        let _cleanup = Cleanup(root.clone());
        let nested = root.join("src").join("ui");
        let bn_dir = root.join("প্রকল্প").join("নথি");
        let hidden_dir = root.join(".hidden-dir");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&bn_dir).unwrap();
        std::fs::create_dir_all(&hidden_dir).unwrap();

        std::fs::write(nested.join("screenshot-card.rs"), b"rust").unwrap();
        std::fs::write(bn_dir.join("স্ক্রিনশট.png"), b"png").unwrap();
        let hidden_file = root.join("hidden-screen.txt");
        std::fs::write(&hidden_file, b"secret").unwrap();
        std::fs::write(hidden_dir.join("deep-screen.txt"), b"secret-dir").unwrap();

        let hf_w = wide_z(&hidden_file);
        let hd_w = wide_z(&hidden_dir);
        unsafe {
            SetFileAttributesW(PCWSTR(hf_w.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap();
            SetFileAttributesW(PCWSTR(hd_w.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap();
        }

        // Hidden off: finds visible nested file with exact rel_dir, skips hidden file & hidden dir.
        let opts = SearchOptions::new(root.clone(), "screen".into(), false);
        let mut hits = Vec::new();
        let done = search_recursive(&opts, &AtomicBool::new(false), |b| hits.extend(b.hits));
        assert!(!done.cancelled);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "screenshot-card.rs");
        assert_eq!(hits[0].rel_dir, r"src\ui");
        assert_eq!(hits[0].positions, vec![0, 1, 2, 3, 4, 5]);

        // Hidden on: finds all 3 matching files across visible and hidden subtrees.
        let opts_hidden = SearchOptions::new(root.clone(), "screen".into(), true);
        let mut hidden_hits = Vec::new();
        let done_h = search_recursive(&opts_hidden, &AtomicBool::new(false), |b| hidden_hits.extend(b.hits));
        assert!(!done_h.cancelled);
        assert_eq!(hidden_hits.len(), 3);

        // Bengali recursive query finds Bengali filename with Bengali rel_dir.
        let opts_bn = SearchOptions::new(root.clone(), "স্ক্রিন".into(), false);
        let mut bn_hits = Vec::new();
        let done_bn = search_recursive(&opts_bn, &AtomicBool::new(false), |b| bn_hits.extend(b.hits));
        assert!(!done_bn.cancelled);
        assert_eq!(bn_hits.len(), 1);
        assert_eq!(bn_hits[0].name, "স্ক্রিনশট.png");
        assert_eq!(bn_hits[0].rel_dir, r"প্রকল্প\নথি");
    }

    #[test]
    fn reparse_point_junction_cycle_does_not_loop_infinitely() {
        let root = test_root("cycle");
        let _cleanup = Cleanup(root.clone());
        let child = root.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("target-note.txt"), b"ok").unwrap();
        let junction = child.join("loop-back");

        let status = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&junction).arg(&root).status().expect("mklink /J");
        assert!(status.success(), "junction creation inside target must succeed");

        let started = Instant::now();
        let opts = SearchOptions::new(root.clone(), "target".into(), false);
        let mut hits = Vec::new();
        let done = search_recursive(&opts, &AtomicBool::new(false), |b| hits.extend(b.hits));
        assert!(!done.cancelled);
        assert!(!done.capped);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(hits.len(), 1, "must not recurse through junction cycle");
        assert_eq!(hits[0].name, "target-note.txt");
    }

    #[test]
    fn rapid_cancellation_stops_promptly_and_skips_unreadable_root() {
        let root = test_root("cancel");
        let _cleanup = Cleanup(root.clone());
        for d in 0..8 {
            let sub = root.join(format!("dir-{d}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..30 {
                std::fs::write(sub.join(format!("match-{d}-{f}.txt")), b"x").unwrap();
            }
        }

        // Pre-cancelled returns immediately with zero hits.
        let opts = SearchOptions { batch_interval: Duration::from_millis(0), ..SearchOptions::new(root.clone(), "match".into(), false) };
        let mut pre_hits = Vec::new();
        let pre_done = search_recursive(&opts, &AtomicBool::new(true), |b| pre_hits.extend(b.hits));
        assert!(pre_done.cancelled);
        assert!(pre_hits.is_empty());

        // Mid-search cancellation inside first batch callback stops promptly.
        let cancel = AtomicBool::new(false);
        let mut batches = 0usize;
        let mid_done = search_recursive(&opts, &cancel, |_| {
            batches += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(mid_done.cancelled);
        assert_eq!(batches, 1);
        assert!(mid_done.total_hits < 240);

        // Missing/unreadable root completes gracefully without error or panic.
        let missing = SearchOptions::new(root.join("does-not-exist"), "match".into(), false);
        let done_missing = search_recursive(&missing, &AtomicBool::new(false), |_| {});
        assert!(!done_missing.cancelled);
        assert_eq!(done_missing.total_hits, 0);
    }
}
