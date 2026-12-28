//! Reproducible 10,000 small-file parallel copy benchmark (`cargo test -p rf-linux --release --test bench_copy_10k -- --nocapture`).
//!
//! Defaults to `/tmp` (`tmpfs`), override with `RF_BENCH_DIR=/path/to/disk/dir` for Btrfs/ext4.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use rayon::prelude::*;
use rf_linux::LinuxPlatform;
use rf_platform::{ConflictPolicy, PlatformFs, ProgressSink, TransferKind, TransferRequest};

const FILE_COUNT: usize = 10_000;
const FILE_BYTES: usize = 4096;

struct TempBenchDir(PathBuf);

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bench_root() -> PathBuf {
    std::env::var_os("RF_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn create_small_files(dir: &Path) {
    let payload = vec![0xABu8; FILE_BYTES];
    (0..FILE_COUNT).into_par_iter().for_each(|i| {
        let p = dir.join(format!("small_{i:05}.bin"));
        let mut f = File::create(p).expect("create small bench file");
        f.write_all(&payload).expect("write small bench payload");
    });
}

#[test]
fn bench_copy_10k_small_files() {
    let root = bench_root().join(format!("rf-linux-copy-10k-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let src_dir = root.join("src");
    let dst_dir = root.join("dst");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::create_dir_all(&dst_dir).expect("create dst dir");
    let _guard = TempBenchDir(root.clone());

    let t_setup = Instant::now();
    create_small_files(&src_dir);
    let setup_ms = t_setup.elapsed().as_secs_f64() * 1000.0;

    let cancelled = Arc::new(AtomicBool::new(false));
    let last_done = Arc::new(AtomicU64::new(0));
    let last_done_cb = last_done.clone();
    let sink = ProgressSink::new(
        cancelled,
        Box::new(move |done, _total, _path| {
            last_done_cb.store(done, Ordering::Relaxed);
        }),
    );

    let t_copy = Instant::now();
    let report = LinuxPlatform
        .transfer_items(
            &TransferRequest {
                sources: vec![src_dir.clone()],
                dest_dir: dst_dir.clone(),
                kind: TransferKind::Copy,
                conflict: ConflictPolicy::Replace,
            },
            Some(&sink),
        )
        .expect("10k small file copy");
    let copy_ms = t_copy.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(report.completed_files, FILE_COUNT as u64);
    assert_eq!(report.completed_bytes, (FILE_COUNT * FILE_BYTES) as u64);
    assert_eq!(last_done.load(Ordering::Relaxed), report.completed_bytes);

    let files_per_sec = FILE_COUNT as f64 / (copy_ms / 1000.0);
    println!(
        "rf-linux 10k small-file copy (dir={}): setup={setup_ms:.1} ms, copy={copy_ms:.2} ms ({files_per_sec:.0} files/s, 6-thread pool)",
        root.display()
    );
}
