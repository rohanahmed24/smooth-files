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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferPrefs {
    pub verify: VerifyMode,
    pub threads: Option<usize>,
}

impl Default for TransferPrefs {
    fn default() -> Self {
        Self { verify: VerifyMode::Off, threads: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConflictAnswer {
    pub choice: ConflictChoice,
    pub apply_to_all: bool,
    pub cancel: bool,
}

/// Non-interactive dispatch used by tests that do not present conflicts.
#[cfg(test)]
pub fn dispatch(request: TransferRequest, control: Arc<TransferControl>, progress: Option<ProgressFn>, on_planned: impl FnOnce(Vec<Conflict>)) -> Result<TransferReceipt, String> {
    dispatch_interactive(request, control, progress, on_planned, |_| Ok(ConflictAnswer { choice: ConflictChoice::KeepBoth, apply_to_all: false, cancel: false }))
}

/// Plan and execute through `files-platform::fastcopy`, then route only the
/// receipt's unresolved/reparse/UAC items through the existing shell worker.
/// A per-conflict resolver runs during planning, before destination reservation or any mutation.
#[cfg(test)]
pub fn dispatch_interactive<F>(request: TransferRequest, control: Arc<TransferControl>, progress: Option<ProgressFn>, on_planned: impl FnOnce(Vec<Conflict>), ask: F) -> Result<TransferReceipt, String>
where
    F: FnMut(&Conflict) -> Result<ConflictAnswer, String>,
{
    dispatch_interactive_with_prefs(request, TransferPrefs::default(), control, progress, on_planned, ask)
}

pub fn dispatch_interactive_with_prefs<F>(
    request: TransferRequest,
    prefs: TransferPrefs,
    control: Arc<TransferControl>,
    progress: Option<ProgressFn>,
    on_planned: impl FnOnce(Vec<Conflict>),
    mut ask: F,
) -> Result<TransferReceipt, String>
where
    F: FnMut(&Conflict) -> Result<ConflictAnswer, String>,
{
    let mut applied: Option<ConflictChoice> = None;
    let plan = fastcopy::plan_with(&request.sources, &request.destination, request.mode, |conflict| {
        if let Some(choice) = applied {
            if control.is_cancelled() {
                return Err("cancelled".into());
            }
            return Ok(choice);
        }
        let answer = ask(conflict)?;
        if answer.cancel {
            return Err("cancelled".into());
        }
        if answer.apply_to_all {
            applied = Some(answer.choice);
        }
        Ok(answer.choice)
    })?;
    if control.is_cancelled() {
        return Err("cancelled".into());
    }
    // A shell-fallback copy/move targets the original source basename inside the destination
    // folder. If a conflict decision chose a renamed sibling (Keep Both on a reparse/mismatch
    // item), fail before any mutation rather than asking the shell to overwrite the original.
    for (src, dst) in &plan.fallback_pairs {
        if src.file_name() != dst.file_name() {
            return Err("Keep Both is not supported for this item".into());
        }
    }
    on_planned(plan.conflicts.clone());
    let mut receipt = fastcopy::execute(&plan, &TransferOptions { verify: prefs.verify, threads: prefs.threads, progress, control: control.clone(), ..Default::default() })?;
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
                    let (receipt, history) = result.as_ref().expect("worker must succeed");
                    assert_eq!(receipt.created, vec![(src.clone(), dest.join("event.txt"))]);
                    assert!(history.is_some(), "a clean copy must produce an undo record");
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

    fn write_file(path: &PathBuf, data: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, data).unwrap();
    }

    fn conflict_setup() -> (Temp, PathBuf, PathBuf, Vec<PathBuf>) {
        let t = temp();
        let dest = t.0.join("dest");
        let src = t.0.join("src");
        std::fs::create_dir(&dest).unwrap();
        std::fs::create_dir(&src).unwrap();
        let mut sources = Vec::new();
        for name in ["a.txt", "b.txt", "c.txt"] {
            let s = src.join(name);
            write_file(&s, format!("new-{name}").as_bytes());
            write_file(&dest.join(name), format!("old-{name}").as_bytes());
            sources.push(s);
        }
        (t, dest, src, sources)
    }

    #[test]
    fn interactive_conflicts_apply_distinct_choices() {
        let (_t, dest, _src, sources) = conflict_setup();
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode: TransferMode::Copy, sources: sources.clone(), destination: dest.clone() };
        let mut asked = Vec::new();
        let mut planned = Vec::new();
        let receipt = dispatch_interactive(
            request,
            control,
            None,
            |c| planned.extend(c),
            |conflict| {
                let name = conflict.src.file_name().unwrap().to_string_lossy().into_owned();
                asked.push(name.clone());
                let choice = match name.as_str() {
                    "a.txt" => ConflictChoice::Replace,
                    "b.txt" => ConflictChoice::KeepBoth,
                    "c.txt" => ConflictChoice::Skip,
                    other => return Err(format!("unexpected conflict {other}")),
                };
                Ok(ConflictAnswer { choice, apply_to_all: false, cancel: false })
            },
        )
        .unwrap();
        assert_eq!(asked, ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(planned.len(), 3);
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"new-a.txt");
        assert_eq!(std::fs::read(dest.join("b.txt")).unwrap(), b"old-b.txt");
        assert_eq!(std::fs::read(dest.join("b (2).txt")).unwrap(), b"new-b.txt");
        assert_eq!(std::fs::read(dest.join("c.txt")).unwrap(), b"old-c.txt");
        assert!(sources.iter().all(|s| s.exists()), "copy must keep sources");
        assert_eq!(receipt.created.len(), 2);
        assert!(receipt.skipped.contains(&sources[2]));
        assert!(receipt.created.iter().any(|(_, d)| d.ends_with("b (2).txt")));
    }

    #[test]
    fn sticky_choice_prompts_once_for_replace_keep_both_and_skip() {
        for choice in [ConflictChoice::Replace, ConflictChoice::KeepBoth, ConflictChoice::Skip] {
            let t = temp();
            let dest = t.0.join("dest");
            let src = t.0.join("src");
            std::fs::create_dir(&dest).unwrap();
            std::fs::create_dir(&src).unwrap();
            let mut sources = Vec::new();
            for name in ["one.txt", "two.txt"] {
                let s = src.join(name);
                write_file(&s, format!("new-{name}").as_bytes());
                write_file(&dest.join(name), format!("old-{name}").as_bytes());
                sources.push(s);
            }
            let control = Arc::new(TransferControl::new());
            let request = TransferRequest { mode: TransferMode::Copy, sources, destination: dest.clone() };
            let mut prompts = 0usize;
            let mut planned = Vec::new();
            let receipt = dispatch_interactive(
                request,
                control,
                None,
                |c| planned.extend(c),
                |_conflict| {
                    prompts += 1;
                    Ok(ConflictAnswer { choice, apply_to_all: true, cancel: false })
                },
            )
            .unwrap();
            assert_eq!(prompts, 1, "apply_to_all must suppress later prompts for {choice:?}");
            assert_eq!(planned.len(), 2);
            match choice {
                ConflictChoice::Replace => {
                    assert_eq!(std::fs::read(dest.join("one.txt")).unwrap(), b"new-one.txt");
                    assert_eq!(std::fs::read(dest.join("two.txt")).unwrap(), b"new-two.txt");
                    assert_eq!(receipt.created.len(), 2);
                }
                ConflictChoice::KeepBoth => {
                    assert_eq!(std::fs::read(dest.join("one.txt")).unwrap(), b"old-one.txt");
                    assert_eq!(std::fs::read(dest.join("one (2).txt")).unwrap(), b"new-one.txt");
                    assert_eq!(std::fs::read(dest.join("two (2).txt")).unwrap(), b"new-two.txt");
                    assert_eq!(receipt.created.len(), 2);
                }
                ConflictChoice::Skip => {
                    assert_eq!(std::fs::read(dest.join("one.txt")).unwrap(), b"old-one.txt");
                    assert_eq!(std::fs::read(dest.join("two.txt")).unwrap(), b"old-two.txt");
                    assert_eq!(receipt.skipped.len(), 2);
                    assert!(receipt.created.is_empty());
                }
            }
        }
    }

    #[test]
    fn cancelling_a_later_conflict_leaves_all_planned_destinations_untouched() {
        let (_t, dest, _src, sources) = conflict_setup();
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode: TransferMode::Copy, sources: sources.clone(), destination: dest.clone() };
        let mut asked = Vec::new();
        let mut planned = Vec::new();
        let result = dispatch_interactive(
            request,
            control,
            None,
            |c| planned.extend(c),
            |conflict| {
                let name = conflict.src.file_name().unwrap().to_string_lossy().into_owned();
                asked.push(name.clone());
                if name == "a.txt" {
                    Ok(ConflictAnswer { choice: ConflictChoice::Replace, apply_to_all: false, cancel: false })
                } else {
                    Ok(ConflictAnswer { choice: ConflictChoice::Skip, apply_to_all: false, cancel: true })
                }
            },
        );
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(asked, ["a.txt", "b.txt"]);
        assert!(planned.is_empty());
        for name in ["a.txt", "b.txt", "c.txt"] {
            assert_eq!(std::fs::read(dest.join(name)).unwrap(), format!("old-{name}").as_bytes());
        }
        assert!(sources.iter().all(|s| s.exists()));
    }

    #[test]
    fn same_path_copy_and_move_semantics_are_safe() {
        for choice in [ConflictChoice::Skip, ConflictChoice::KeepBoth, ConflictChoice::Replace] {
            let t = temp();
            let dir = t.0.clone();
            let src = dir.join("self.txt");
            write_file(&src, b"same");
            let control = Arc::new(TransferControl::new());
            let request = TransferRequest { mode: TransferMode::Copy, sources: vec![src.clone()], destination: dir.clone() };
            let mut prompts = 0;
            let result = dispatch_interactive(
                request,
                control,
                None,
                |_| {},
                |_| {
                    prompts += 1;
                    Ok(ConflictAnswer { choice, apply_to_all: false, cancel: false })
                },
            );
            assert_eq!(prompts, 1);
            match choice {
                ConflictChoice::Skip => {
                    let receipt = result.unwrap();
                    assert_eq!(receipt.skipped, vec![src.clone()]);
                    assert!(receipt.created.is_empty());
                    assert_eq!(std::fs::read(&src).unwrap(), b"same");
                }
                ConflictChoice::KeepBoth => {
                    let receipt = result.unwrap();
                    assert!(!receipt.created.is_empty());
                    assert_eq!(std::fs::read(&src).unwrap(), b"same");
                    assert_eq!(std::fs::read(dir.join("self (2).txt")).unwrap(), b"same");
                }
                ConflictChoice::Replace => {
                    assert_eq!(result.unwrap_err(), "An item cannot be copied onto itself");
                    assert_eq!(std::fs::read(&src).unwrap(), b"same");
                }
            }
        }
        let t = temp();
        let src = t.0.join("move.txt");
        write_file(&src, b"move");
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode: TransferMode::Move, sources: vec![src.clone()], destination: t.0.clone() };
        let receipt = dispatch_interactive(request, control, None, |_| {}, |_| Err("must not prompt".into())).unwrap();
        assert_eq!(receipt.skipped, vec![src.clone()]);
        assert_eq!(std::fs::read(&src).unwrap(), b"move");
    }

    #[test]
    fn duplicate_source_basenames_reserve_distinct_keep_both_names() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        write_file(&dest.join("dup.txt"), b"old");
        let s1 = t.0.join("s1").join("dup.txt");
        let s2 = t.0.join("s2").join("dup.txt");
        write_file(&s1, b"one");
        write_file(&s2, b"two");
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode: TransferMode::Copy, sources: vec![s1, s2], destination: dest.clone() };
        let mut prompts = 0;
        let receipt = dispatch_interactive(
            request,
            control,
            None,
            |_| {},
            |_| {
                prompts += 1;
                Ok(ConflictAnswer { choice: ConflictChoice::KeepBoth, apply_to_all: false, cancel: false })
            },
        )
        .unwrap();
        assert_eq!(prompts, 2);
        assert_eq!(std::fs::read(dest.join("dup.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(dest.join("dup (2).txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(dest.join("dup (3).txt")).unwrap(), b"two");
        assert_eq!(receipt.created.len(), 2);
    }

    #[test]
    fn dropped_conflict_reply_channel_cancels_worker() {
        let t = temp();
        let dest = t.0.join("dest");
        std::fs::create_dir(&dest).unwrap();
        let src = t.0.join("reply.txt");
        write_file(&src, b"new");
        write_file(&dest.join("reply.txt"), b"old");
        let control = Arc::new(TransferControl::new());
        let request = TransferRequest { mode: TransferMode::Copy, sources: vec![src.clone()], destination: dest.clone() };
        type TransferDoneResult = std::result::Result<(fastcopy::TransferReceipt, Option<crate::history::HistoryRecord>), String>;
        let conflict_seen = Arc::new(Mutex::new(false));
        let done: Arc<Mutex<Option<TransferDoneResult>>> = Arc::new(Mutex::new(None));
        let c_seen = conflict_seen.clone();
        let d_done = done.clone();
        let src_for_event = src.clone();
        crate::jobs::run_transfer(99, request, control, move |msg| match msg {
            crate::jobs::Msg::TransferConflict { id, conflict, src_modified, dst_modified, reply } => {
                assert_eq!(id, 99);
                assert_eq!(conflict.src, src_for_event);
                assert!(src_modified.is_some() && dst_modified.is_some());
                *c_seen.lock().unwrap() = true;
                drop(reply);
            }
            crate::jobs::Msg::TransferDone { id, result } => {
                assert_eq!(id, 99);
                *d_done.lock().unwrap() = Some(result);
            }
            _ => {}
        });
        assert!(*conflict_seen.lock().unwrap(), "worker must request a conflict decision");
        match done.lock().unwrap().take().expect("missing TransferDone") {
            Err(err) => assert_eq!(err, "cancelled"),
            Ok(_) => panic!("dropping the reply channel must cancel, not continue"),
        }
        assert_eq!(std::fs::read(dest.join("reply.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(&src).unwrap(), b"new");
    }
}
