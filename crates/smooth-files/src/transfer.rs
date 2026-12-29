//! Host-facing shared transfer dispatch. Both the paste worker and unit tests call
//! `dispatch`, so the tested path is the real Copy/Move backend path.

use smooth_platform::fastcopy::{self, Conflict, ConflictChoice, ProgressFn, TransferControl, TransferMode, TransferOptions, TransferReceipt, VerifyMode};
use smooth_platform::fileops;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct TransferRequest {
    pub mode: TransferMode,
    pub sources: Vec<PathBuf>,
    pub destination: PathBuf,
}

/// Plan and execute through `files-platform::fastcopy`, then route only the
/// receipt's unresolved/reparse/UAC items through the existing shell worker.
pub fn dispatch(request: TransferRequest, control: Arc<TransferControl>, progress: Option<ProgressFn>, on_planned: impl FnOnce(Vec<Conflict>)) -> Result<TransferReceipt, String> {
    let plan = fastcopy::plan(&request.sources, &request.destination, request.mode, ConflictChoice::KeepBoth)?;
    on_planned(plan.conflicts.clone());
    let mut receipt = fastcopy::execute(&plan, &TransferOptions { verify: VerifyMode::Off, threads: None, progress, control: control.clone(), ..Default::default() })?;
    if !receipt.shell_fallback.is_empty() {
        let pairs: Vec<(PathBuf, PathBuf)> = if receipt.fallback_pairs.is_empty() {
            receipt.shell_fallback.iter().filter_map(|s| s.file_name().map(|n| (s.clone(), request.destination.join(n)))).collect()
        } else {
            receipt.fallback_pairs.clone()
        };
        let mut groups: BTreeMap<PathBuf, Vec<(PathBuf, PathBuf)>> = BTreeMap::new();
        for (src, dst) in pairs {
            if let Some(parent) = dst.parent() {
                groups.entry(parent.to_path_buf()).or_default().push((src, dst));
            }
        }
        for (parent, items) in groups {
            if control.is_cancelled() {
                return Err("cancelled".into());
            }
            for (_, dst) in &items {
                if dst.exists() {
                    return Err(format!("Shell fallback destination already exists: {}", dst.display()));
                }
            }
            let sources: Vec<PathBuf> = items.iter().map(|(src, _)| src.clone()).collect();
            let op = match request.mode {
                TransferMode::Copy => fileops::FileOp::Copy { sources, destination: parent.clone() },
                TransferMode::Move => fileops::FileOp::Move { sources, destination: parent.clone() },
            };
            let (tx, rx) = mpsc::channel();
            fileops::submit(0, op, move |done| {
                let _ = tx.send(done);
            })?;
            let done = rx.recv().map_err(|_| "Shell fallback worker stopped".to_string())?;
            done.result?;
            for (src, dst) in items {
                let arrived = dst.exists();
                let source_done = request.mode == TransferMode::Copy || !src.exists();
                if !arrived || !source_done {
                    return Err(format!("Shell fallback did not complete for {}", src.display()));
                }
                match request.mode {
                    TransferMode::Copy => receipt.created.push((src, dst)),
                    TransferMode::Move => receipt.moved.push((src, dst)),
                }
            }
        }
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp() -> Temp {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let base = repo.join("target").join("v02-phase2-verification").join("fastcopy").join("host-tests");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = base.join(format!("{}-{}-{}", std::process::id(), stamp, NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn run_copy_or_move(mode: TransferMode) {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("note.txt");
        let body = b"host transfer integration";
        std::fs::write(&src, body).unwrap();
        let progress: Arc<Mutex<Vec<fastcopy::TransferProgress>>> = Arc::new(Mutex::new(Vec::new()));
        let p2 = progress.clone();
        let progress_fn: ProgressFn = Arc::new(move |p| {
            p2.lock().unwrap().push(p);
        });
        let mut planned = Vec::new();
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode, sources: vec![src.clone()], destination: dest.clone() };
        let receipt = dispatch(request, control, Some(progress_fn), |c| planned.extend(c)).unwrap();
        let dst = dest.join("note.txt");
        assert_eq!(std::fs::read(&dst).unwrap(), body);
        match mode {
            TransferMode::Copy => {
                assert_eq!(receipt.created, vec![(src.clone(), dst.clone())]);
                assert!(src.exists());
            }
            TransferMode::Move => {
                assert_eq!(receipt.moved, vec![(src.clone(), dst.clone())]);
                assert!(!src.exists());
            }
        }
        assert!(receipt.skipped.is_empty());
        let events = progress.lock().unwrap();
        assert!(!events.is_empty(), "transfer must emit progress updates");
        assert_eq!(events.last().unwrap().files_done, 1);
        assert_eq!(events.last().unwrap().bytes_done, body.len() as u64);
        assert!(planned.is_empty());
    }

    #[test]
    fn copy_paste_dispatch_emits_receipt_and_progress() {
        run_copy_or_move(TransferMode::Copy);
    }

    #[test]
    fn move_paste_dispatch_emits_receipt_and_progress() {
        run_copy_or_move(TransferMode::Move);
    }

    #[test]
    fn worker_event_path_emits_started_progress_and_done() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("event.txt");
        std::fs::write(&src, b"worker events").unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode: TransferMode::Copy, sources: vec![src.clone()], destination: dest.clone() };
        crate::jobs::run_transfer(77, request, control, move |msg| sink.lock().unwrap().push(msg));
        let events = events.lock().unwrap();
        let mut started_at = None;
        let mut progress_at = None;
        let mut done_at = None;
        for (i, event) in events.iter().enumerate() {
            match event {
                crate::jobs::Msg::TransferStarted { id, conflicts } if *id == 77 => {
                    assert!(conflicts.is_empty());
                    started_at = Some(i);
                }
                crate::jobs::Msg::TransferProgress { id, progress } if *id == 77 => {
                    if progress.bytes_done > 0 {
                        progress_at = Some(i);
                    }
                }
                crate::jobs::Msg::TransferDone { id, result } if *id == 77 => {
                    let receipt = result.as_ref().expect("worker must succeed");
                    assert_eq!(receipt.created, vec![(src.clone(), dest.join("event.txt"))]);
                    done_at = Some(i);
                }
                _ => {}
            }
        }
        assert!(started_at.is_some(), "missing TransferStarted");
        assert!(progress_at.is_some(), "missing TransferProgress");
        assert!(done_at.is_some(), "missing TransferDone");
        assert!(started_at < progress_at && progress_at < done_at);
    }
}
