//! Isolated benchmark: files-platform::fastcopy vs Windows IFileOperation.
//! Run from repo root: cargo run --release -p files-platform --example bench_fastcopy
//! Everything is created and deleted under target/v02-phase2-verification/fastcopy/bench/.

use smooth_platform::{fastcopy, fileops};
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SMALL_DIRS: usize = 20;
const SMALL_PER_DIR: usize = 100;
const SMALL_SIZE: usize = 4096;
const LARGE_SIZE: usize = 128 * 1024 * 1024;
const TOTAL_FILES: usize = SMALL_DIRS * SMALL_PER_DIR + 1;
const TOTAL_BYTES: u64 = (SMALL_DIRS * SMALL_PER_DIR * SMALL_SIZE + LARGE_SIZE) as u64;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_fixture(src: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for d in 0..SMALL_DIRS {
        let dir = src.join(format!("dir-{d:02}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..SMALL_PER_DIR {
            let mut block = vec![(d * 7 + f * 13) as u8; SMALL_SIZE];
            block[..4].copy_from_slice(&(d as u32).to_le_bytes());
            block[4..8].copy_from_slice(&(f as u32).to_le_bytes());
            fs::write(dir.join(format!("file-{f:03}.dat")), &block).unwrap();
        }
        roots.push(dir);
    }
    let large = src.join("large-128m.bin");
    let mut file = File::create(&large).unwrap();
    let chunk = vec![0xA5u8; 1024 * 1024];
    for _ in 0..(LARGE_SIZE / chunk.len()) {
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

fn verify_destination(roots: &[PathBuf], dest: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    for root in roots {
        let name = root.file_name().unwrap();
        let start = dest.join(name);
        if root.is_dir() {
            let mut stack = vec![start];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        stack.push(path);
                    } else {
                        let rel = path.strip_prefix(dest).unwrap();
                        let original = roots[0].parent().unwrap().join(rel);
                        assert!(same_file(&original, &path), "content mismatch: {}", path.display());
                        files += 1;
                        bytes += fs::metadata(&path).unwrap().len();
                    }
                }
            }
        } else {
            assert!(same_file(root, &start), "content mismatch: {}", start.display());
            files += 1;
            bytes += fs::metadata(&start).unwrap().len();
        }
    }
    (files, bytes)
}

fn run_shell_copy(roots: &[PathBuf], dest: &Path) -> f64 {
    fs::create_dir_all(dest).unwrap();
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    fileops::submit(1, fileops::FileOp::Copy { sources: roots.to_vec(), destination: dest.to_path_buf() }, move |done| {
        let _ = tx.send(done);
    })
    .unwrap();
    let done = rx.recv_timeout(Duration::from_secs(600)).expect("IFileOperation timeout");
    done.result.expect("IFileOperation failed");
    started.elapsed().as_secs_f64() * 1000.0
}

fn main() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let out_root = repo.join("target").join("v02-phase2-verification").join("fastcopy");
    let bench_root = out_root.join("bench");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let run_root = bench_root.join(format!("run-{}-{}", std::process::id(), stamp));
    let src = run_root.join("src");
    let fast_dest = run_root.join("fast-dest");
    let shell_dest = run_root.join("shell-dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&fast_dest).unwrap();
    let _cleanup = Cleanup(run_root.clone());
    let roots = make_fixture(&src);

    let workers = fastcopy::default_workers(&roots[0], &fast_dest);
    let t0 = Instant::now();
    let plan = fastcopy::plan(&roots, &fast_dest, fastcopy::TransferMode::Copy, fastcopy::ConflictChoice::KeepBoth).unwrap();
    let receipt = fastcopy::execute(&plan, &fastcopy::TransferOptions { threads: None, ..Default::default() }).unwrap();
    let fast_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (fast_files, fast_bytes) = verify_destination(&roots, &fast_dest);
    assert_eq!(fast_files, TOTAL_FILES);
    assert_eq!(fast_bytes, TOTAL_BYTES);
    assert_eq!(receipt.created.len(), TOTAL_FILES, "native receipt count mismatch");
    assert!(receipt.skipped.is_empty() && receipt.shell_fallback.is_empty());

    let shell_ms = run_shell_copy(&roots, &shell_dest);
    let (shell_files, shell_bytes) = verify_destination(&roots, &shell_dest);
    assert_eq!(shell_files, TOTAL_FILES);
    assert_eq!(shell_bytes, TOTAL_BYTES);

    let fast_s = fast_ms / 1000.0;
    let shell_s = shell_ms / 1000.0;
    let speedup = shell_ms / fast_ms;
    let json = format!(
        "{{\n  \"benchmark\": \"fastcopy vs IFileOperation isolated Copy\",\n  \"files\": {TOTAL_FILES},\n  \"small_files\": {SMALL_FILES},\n  \"small_size_bytes\": {SMALL_SIZE},\n  \"large_size_bytes\": {LARGE_SIZE},\n  \"total_bytes\": {TOTAL_BYTES},\n  \"worker_count\": {workers},\n  \"fastcopy_ms\": {fast_ms:.3},\n  \"ifileoperation_ms\": {shell_ms:.3},\n  \"fastcopy_mb_per_s\": {fast_mb:.3},\n  \"ifileoperation_mb_per_s\": {shell_mb:.3},\n  \"fastcopy_files_per_s\": {fast_fps:.1},\n  \"ifileoperation_files_per_s\": {shell_fps:.1},\n  \"speedup\": {speedup:.3},\n  \"validation\": {{\"fastcopy_files\": {fast_files}, \"fastcopy_bytes\": {fast_bytes}, \"ifileoperation_files\": {shell_files}, \"ifileoperation_bytes\": {shell_bytes}, \"content_equal\": true}}\n}}\n",
        SMALL_FILES = SMALL_DIRS * SMALL_PER_DIR,
        fast_mb = TOTAL_BYTES as f64 / 1e6 / fast_s,
        shell_mb = TOTAL_BYTES as f64 / 1e6 / shell_s,
        fast_fps = TOTAL_FILES as f64 / fast_s,
        shell_fps = TOTAL_FILES as f64 / shell_s,
    );
    let json_path = out_root.join("bench.json");
    fs::write(&json_path, json).unwrap();
    // Clean up only this run's owned fixture/destinations; evidence JSON stays.
    fs::remove_dir_all(&run_root).unwrap();
    println!("{}", fs::read_to_string(&json_path).unwrap());
}
