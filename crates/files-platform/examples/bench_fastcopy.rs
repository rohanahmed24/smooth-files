//! Split isolated benchmark: files-platform::fastcopy vs Windows IFileOperation.
//! Run from repo root: cargo run --release -p files-platform --example bench_fastcopy
//! Everything is created and deleted under target/v02-phase2-verification/fastcopy/bench/.

use smooth_platform::{fastcopy, fileops};
use std::fmt::Write as FmtWrite;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write as IoWrite};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const SMALL_BATCHES: usize = 4;
const SMALL_CHUNKS_PER_BATCH: usize = 5;
const SMALL_DIRS: usize = SMALL_BATCHES * SMALL_CHUNKS_PER_BATCH;
const SMALL_PER_DIR: usize = 100;
const SMALL_SIZE: usize = 4096;
const SMALL_FILES: usize = SMALL_DIRS * SMALL_PER_DIR;
const SMALL_BYTES: u64 = (SMALL_FILES * SMALL_SIZE) as u64;
const LARGE_SIZE: usize = 128 * 1024 * 1024;
const MIXED_FILES: usize = SMALL_FILES + 1;
const MIXED_BYTES: u64 = SMALL_BYTES + LARGE_SIZE as u64;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct EngineRun {
    ms: f64,
    plan_ms: f64,
    exec_ms: f64,
    workers: usize,
}

struct Trial {
    order: &'static str,
    native: EngineRun,
    shell_ms: f64,
}

struct Workload {
    key: &'static str,
    label: &'static str,
    files: usize,
    bytes: u64,
    trials: Vec<Trial>,
    median_native_ms: f64,
    median_shell_ms: f64,
}

struct TuningRun {
    requested: usize,
    effective: usize,
    runs: Vec<f64>,
}

struct IoRun {
    mode: &'static str,
    threshold: u64,
    runs: Vec<f64>,
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    if n == 0 {
        return f64::NAN;
    }
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

fn make_fixture(src: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for batch in 0..SMALL_BATCHES {
        let batch_dir = src.join(format!("batch-{batch:02}"));
        fs::create_dir_all(&batch_dir).unwrap();
        for chunk in 0..SMALL_CHUNKS_PER_BATCH {
            let d = batch * SMALL_CHUNKS_PER_BATCH + chunk;
            let dir = batch_dir.join(format!("chunk-{chunk:02}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..SMALL_PER_DIR {
                let mut block = vec![((d * 7 + f * 13) & 0xFF) as u8; SMALL_SIZE];
                block[..4].copy_from_slice(&(d as u32).to_le_bytes());
                block[4..8].copy_from_slice(&(f as u32).to_le_bytes());
                for (i, b) in block[16..].iter_mut().enumerate() {
                    *b = (((i * 31) + d * 17 + f * 29) & 0xFF) as u8;
                }
                fs::write(dir.join(format!("file-{f:03}.dat")), &block).unwrap();
            }
        }
        roots.push(batch_dir);
    }
    let large = src.join("large-128m.bin");
    let mut file = File::create(&large).unwrap();
    let mut chunk = vec![0u8; 1024 * 1024];
    for (i, b) in chunk.iter_mut().enumerate() {
        *b = ((i * 17 + 11) & 0xFF) as u8;
    }
    for i in 0..(LARGE_SIZE / chunk.len()) {
        chunk[..8].copy_from_slice(&(i as u64).to_le_bytes());
        chunk[8..16].copy_from_slice(&((i as u64) ^ 0x5A5A_5A5A_5A5A_5A5A_u64).to_le_bytes());
        file.write_all(&chunk).unwrap();
    }
    file.flush().unwrap();
    roots.push(large);
    roots
}

fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else { return false };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(fa), Ok(fb)) = (File::open(a), File::open(b)) else { return false };
    let mut ra = BufReader::new(fa);
    let mut rb = BufReader::new(fb);
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        let na = match ra.read(&mut ba) {
            Ok(n) => n,
            Err(_) => return false,
        };
        let nb = match rb.read(&mut bb) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

fn verify_tree(src_parent: &Path, roots: &[PathBuf], dest: &Path) -> Result<(usize, u64), String> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut stack: Vec<PathBuf> = roots.to_vec();
    while let Some(root) = stack.pop() {
        let rel = root.strip_prefix(src_parent).map_err(|e| format!("root-prefix: {e}"))?;
        let start = dest.join(rel);
        if root.is_dir() {
            let mut dirs = vec![(root.clone(), start)];
            while let Some((src_dir, dst_dir)) = dirs.pop() {
                for entry in fs::read_dir(&src_dir).map_err(|e| format!("src read {}: {e}", src_dir.display()))? {
                    let path = entry.map_err(|e| e.to_string())?.path();
                    let dpath = dst_dir.join(path.file_name().unwrap());
                    if path.is_dir() {
                        dirs.push((path, dpath));
                    } else {
                        if !same_file(&path, &dpath) {
                            return Err(format!("content mismatch: {}", dpath.display()));
                        }
                        files += 1;
                        bytes += fs::metadata(&dpath).unwrap().len();
                    }
                }
            }
        } else {
            if !same_file(&root, &start) {
                return Err(format!("content mismatch: {}", start.display()));
            }
            files += 1;
            bytes += fs::metadata(&start).unwrap().len();
        }
    }
    Ok((files, bytes))
}

fn whole_tree_count(dest: &Path) -> Result<(usize, u64), String> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut stack = vec![dest.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| format!("dest read {}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files += 1;
                bytes += fs::metadata(&path).unwrap().len();
            }
        }
    }
    Ok((files, bytes))
}

fn native_checked(src_parent: &Path, roots: &[PathBuf], dest: &Path, threads: Option<usize>, threshold: u64, expected_files: usize, expected_bytes: u64) -> Result<EngineRun, String> {
    fs::create_dir_all(dest).map_err(|e| format!("dest: {e}"))?;
    let default_workers = fastcopy::default_workers(&roots[0], dest);
    let plan_started = Instant::now();
    let plan = fastcopy::plan(roots, dest, fastcopy::TransferMode::Copy, fastcopy::ConflictChoice::KeepBoth)?;
    let plan_ms = plan_started.elapsed().as_secs_f64() * 1000.0;
    if !plan.skipped.is_empty() || !plan.shell_fallback.is_empty() {
        return Err("native plan unexpectedly skipped/fallback".into());
    }
    let effective = threads.unwrap_or(default_workers).clamp(1, 32).min(expected_files.max(1));
    let options = fastcopy::TransferOptions { threads, unbuffered_threshold: threshold, ..Default::default() };
    let exec_started = Instant::now();
    let receipt = fastcopy::execute(&plan, &options)?;
    let exec_ms = exec_started.elapsed().as_secs_f64() * 1000.0;
    if !receipt.skipped.is_empty() || !receipt.shell_fallback.is_empty() || receipt.cancelled {
        return Err("native receipt has skipped/fallback/cancelled".into());
    }
    if receipt.created.len() != expected_files {
        return Err(format!("native receipt {} != {expected_files}", receipt.created.len()));
    }
    let (vf, vb) = verify_tree(src_parent, roots, dest)?;
    let (af, ab) = whole_tree_count(dest)?;
    if vf != expected_files || vb != expected_bytes || af != expected_files || ab != expected_bytes {
        return Err(format!("native verify mismatch v=({vf},{vb}) all=({af},{ab}) expected=({expected_files},{expected_bytes})"));
    }
    fs::remove_dir_all(dest).map_err(|e| format!("cleanup: {e}"))?;
    Ok(EngineRun { ms: plan_ms + exec_ms, plan_ms, exec_ms, workers: effective })
}

fn shell_checked(src_parent: &Path, roots: &[PathBuf], dest: &Path, expected_files: usize, expected_bytes: u64) -> Result<f64, String> {
    fs::create_dir_all(dest).map_err(|e| format!("dest: {e}"))?;
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    fileops::submit(1, fileops::FileOp::Copy { sources: roots.to_vec(), destination: dest.to_path_buf() }, move |done| {
        let _ = tx.send(done);
    })
    .map_err(|e| format!("submit: {e}"))?;
    let done = rx.recv().map_err(|_| "IFileOperation worker stopped".to_string())?;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    done.result?;
    let (vf, vb) = verify_tree(src_parent, roots, dest)?;
    let (af, ab) = whole_tree_count(dest)?;
    if vf != expected_files || vb != expected_bytes || af != expected_files || ab != expected_bytes {
        return Err(format!("shell verify mismatch v=({vf},{vb}) all=({af},{ab}) expected=({expected_files},{expected_bytes})"));
    }
    fs::remove_dir_all(dest).map_err(|e| format!("cleanup: {e}"))?;
    Ok(ms)
}

fn measure_workload(run_root: &Path, src_parent: &Path, key: &'static str, label: &'static str, roots: &[PathBuf], expected_files: usize, expected_bytes: u64) -> Result<Workload, String> {
    let mut trials = Vec::new();
    for trial in 0..2 {
        let order = if trial == 0 { "native_first" } else { "shell_first" };
        let native_dest = run_root.join(format!("dest-{key}-{trial}-native"));
        let shell_dest = run_root.join(format!("dest-{key}-{trial}-shell"));
        let default_threshold = fastcopy::TransferOptions::default().unbuffered_threshold;
        let (native, shell_ms) = if trial == 0 {
            let n = native_checked(src_parent, roots, &native_dest, None, default_threshold, expected_files, expected_bytes)?;
            let s = shell_checked(src_parent, roots, &shell_dest, expected_files, expected_bytes)?;
            (n, s)
        } else {
            let s = shell_checked(src_parent, roots, &shell_dest, expected_files, expected_bytes)?;
            let n = native_checked(src_parent, roots, &native_dest, None, default_threshold, expected_files, expected_bytes)?;
            (n, s)
        };
        trials.push(Trial { order, native, shell_ms });
    }
    let median_native_ms = median(trials.iter().map(|t| t.native.ms).collect());
    let median_shell_ms = median(trials.iter().map(|t| t.shell_ms).collect());
    if !(median_native_ms.is_finite() && median_shell_ms.is_finite() && median_native_ms > 0.0) {
        return Err("invalid timing".into());
    }
    Ok(Workload { key, label, files: expected_files, bytes: expected_bytes, trials, median_native_ms, median_shell_ms })
}

fn tuning_workers(run_root: &Path, src_parent: &Path, small_roots: &[PathBuf]) -> Result<Vec<TuningRun>, String> {
    let mut out = Vec::new();
    for requested in [4usize, 8, 12, 16] {
        let mut runs = Vec::new();
        let mut effective = 0usize;
        for rep in 0..2 {
            let dest = run_root.join(format!("tune-workers-{requested}-{rep}"));
            let run = native_checked(src_parent, small_roots, &dest, Some(requested), fastcopy::TransferOptions::default().unbuffered_threshold, SMALL_FILES, SMALL_BYTES)?;
            effective = run.workers;
            runs.push(run.ms);
        }
        out.push(TuningRun { requested, effective, runs });
    }
    Ok(out)
}

fn tuning_io(run_root: &Path, src_parent: &Path, large_roots: &[PathBuf]) -> Result<Vec<IoRun>, String> {
    let mut cached = Vec::new();
    let mut unbuffered = Vec::new();
    for rep in 0..2 {
        for (mode, threshold) in [("cached", u64::MAX), ("unbuffered", fastcopy::LARGE_FILE_THRESHOLD)] {
            let dest = run_root.join(format!("tune-io-{mode}-{rep}"));
            let run = native_checked(src_parent, large_roots, &dest, None, threshold, 1, LARGE_SIZE as u64)?;
            if mode == "cached" {
                cached.push(run.ms);
            } else {
                unbuffered.push(run.ms);
            }
        }
    }
    Ok(vec![IoRun { mode: "cached", threshold: u64::MAX, runs: cached }, IoRun { mode: "unbuffered", threshold: fastcopy::LARGE_FILE_THRESHOLD, runs: unbuffered }])
}

fn write_json(path: &Path, workloads: &[Workload], workers: &[TuningRun], io: &[IoRun]) -> Result<(), String> {
    let mut out = String::new();
    let fmt_result: Result<(), std::fmt::Error> = (|| {
        writeln!(&mut out, "{{").unwrap();
        writeln!(&mut out, "  \"benchmark\": \"fastcopy vs IFileOperation split isolated Copy\",")?;
        writeln!(&mut out, "  \"unit\": \"ms\",")?;
        writeln!(&mut out, "  \"workloads\": [")?;
        for (wi, w) in workloads.iter().enumerate() {
            writeln!(&mut out, "    {{").unwrap();
            writeln!(&mut out, "      \"key\": \"{}\", \"label\": \"{}\", \"files\": {}, \"bytes\": {},", w.key, w.label, w.files, w.bytes)?;
            writeln!(&mut out, "      \"trials\": [")?;
            for (ti, t) in w.trials.iter().enumerate() {
                writeln!(
                    &mut out,
                    "        {{\"order\": \"{}\", \"native_ms\": {:.3}, \"native_plan_ms\": {:.3}, \"native_exec_ms\": {:.3}, \"native_workers\": {}, \"shell_ms\": {:.3}, \"speedup\": {:.3}}}{}",
                    t.order,
                    t.native.ms,
                    t.native.plan_ms,
                    t.native.exec_ms,
                    t.native.workers,
                    t.shell_ms,
                    t.shell_ms / t.native.ms,
                    if ti + 1 == w.trials.len() { "" } else { "," }
                )?;
            }
            writeln!(&mut out, "      ],")?;
            let speedup = w.median_shell_ms / w.median_native_ms;
            let ns = (w.median_native_ms / 1000.0).max(1e-9);
            let ss = (w.median_shell_ms / 1000.0).max(1e-9);
            writeln!(
            &mut out,
            "      \"median_native_ms\": {:.3}, \"median_shell_ms\": {:.3}, \"speedup\": {:.3}, \"native_files_per_s\": {:.1}, \"shell_files_per_s\": {:.1}, \"native_mb_per_s\": {:.3}, \"shell_mb_per_s\": {:.3}",
            w.median_native_ms,
            w.median_shell_ms,
            speedup,
            w.files as f64 / ns,
            w.files as f64 / ss,
            w.bytes as f64 / 1e6 / ns,
            w.bytes as f64 / 1e6 / ss
        )?;
            writeln!(&mut out, "    }}{}", if wi + 1 == workloads.len() { "" } else { "," })?;
        }
        writeln!(&mut out, "  ],")?;
        writeln!(&mut out, "  \"tuning\": {{")?;
        writeln!(&mut out, "    \"workers_small\": [")?;
        for (i, t) in workers.iter().enumerate() {
            let mut runs = String::new();
            for (j, r) in t.runs.iter().enumerate() {
                if j > 0 {
                    runs.push_str(", ");
                }
                let _ = write!(&mut runs, "{r:.3}");
            }
            let med = median(t.runs.clone());
            writeln!(
                &mut out,
                "      {{\"requested\": {}, \"effective\": {}, \"runs\": [{}], \"median_ms\": {:.3}}}{}",
                t.requested,
                t.effective,
                runs,
                med,
                if i + 1 == workers.len() { "" } else { "," }
            )?;
        }
        writeln!(&mut out, "    ],")?;
        writeln!(&mut out, "    \"io_large\": [")?;
        for (i, t) in io.iter().enumerate() {
            let mut runs = String::new();
            for (j, r) in t.runs.iter().enumerate() {
                if j > 0 {
                    runs.push_str(", ");
                }
                let _ = write!(&mut runs, "{r:.3}");
            }
            let med = median(t.runs.clone());
            writeln!(
                &mut out,
                "      {{\"mode\": \"{}\", \"threshold_bytes\": {}, \"runs\": [{}], \"median_ms\": {:.3}}}{}",
                t.mode,
                t.threshold,
                runs,
                med,
                if i + 1 == io.len() { "" } else { "," }
            )?;
        }
        writeln!(&mut out, "    ]")?;
        writeln!(&mut out, "  }}")?;
        writeln!(&mut out, "}}").unwrap();
        Ok(())
    })();
    fmt_result.map_err(|e| e.to_string())?;
    fs::write(path, out).map_err(|e| format!("write json: {e}"))
}

fn main() {
    if let Err(err) = run() {
        eprintln!("benchmark failed: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let out_root = repo.join("target").join("v02-phase2-verification").join("fastcopy");
    let bench_root = out_root.join("bench");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let run_root = bench_root.join(format!("run-{}-{}", std::process::id(), stamp));
    let src = run_root.join("src");
    fs::create_dir_all(&src).map_err(|e| format!("src: {e}"))?;
    let _cleanup = Cleanup(run_root.clone());
    let roots = make_fixture(&src);
    let small_roots = roots[..SMALL_BATCHES].to_vec();
    let large_roots = roots[SMALL_BATCHES..].to_vec();

    let workers = tuning_workers(&run_root, &src, &small_roots)?;
    let io = tuning_io(&run_root, &src, &large_roots)?;

    let a = measure_workload(&run_root, &src, "A", "small files only", &small_roots, SMALL_FILES, SMALL_BYTES)?;
    let b = measure_workload(&run_root, &src, "B", "large file only", &large_roots, 1, LARGE_SIZE as u64)?;
    let c = measure_workload(&run_root, &src, "C", "mixed", &roots, MIXED_FILES, MIXED_BYTES)?;
    let path = out_root.join("bench-split.json");
    write_json(&path, &[a, b, c], &workers, &io)?;
    fs::remove_dir_all(&run_root).map_err(|e| format!("cleanup run: {e}"))?;
    let leftovers = fs::read_dir(&bench_root).map(|it| it.count()).unwrap_or(0);
    if leftovers != 0 {
        return Err(format!("bench directory not empty: {leftovers} entries"));
    }
    println!("{}", fs::read_to_string(&path).map_err(|e| format!("read json: {e}"))?);
    Ok(())
}
