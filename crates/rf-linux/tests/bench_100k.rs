//! Reproducible 100,000-file directory listing benchmark (`cargo test -p rf-linux --release -- --nocapture`).
//!
//! Defaults to `/tmp` (override with `RF_BENCH_DIR=/path/to/disk/dir` to measure on-disk Btrfs/ext4).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use rf_linux::LinuxPlatform;
use rf_platform::PlatformFs;

const FILE_COUNT: usize = 100_000;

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

fn create_files_fast(dir: &Path, count: usize) {
    (0..count).into_par_iter().for_each(|i| {
        let name = format!("file_{i:06}.txt");
        let _ = File::create(dir.join(name)).expect("create bench file");
    });
}

#[test]
fn bench_list_100k_files() {
    let dir_path = bench_root().join(format!("rf-linux-bench-100k-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir_path);
    fs::create_dir_all(&dir_path).expect("create bench dir");
    let _guard = TempBenchDir(dir_path.clone());

    let t_setup = Instant::now();
    create_files_fast(&dir_path, FILE_COUNT);
    let setup_ms = t_setup.elapsed().as_secs_f64() * 1000.0;

    // Cold pass immediately after creation
    let mut cold_count = 0usize;
    let t_cold = Instant::now();
    LinuxPlatform
        .list_dir(&dir_path, 4096, &|| false, &mut |batch| {
            cold_count += batch.len();
        })
        .expect("cold list_dir");
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cold_count, FILE_COUNT);

    // Warm passes (3 iterations, take minimum)
    let mut warm_best_ms = f64::MAX;
    for _ in 0..3 {
        let mut warm_count = 0usize;
        let t_warm = Instant::now();
        LinuxPlatform
            .list_dir(&dir_path, 4096, &|| false, &mut |batch| {
                warm_count += batch.len();
            })
            .expect("warm list_dir");
        let ms = t_warm.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(warm_count, FILE_COUNT);
        warm_best_ms = warm_best_ms.min(ms);
    }

    println!(
        "rf-linux 100k bench (dir={}): setup={setup_ms:.1} ms, cold={cold_ms:.2} ms, warm_best={warm_best_ms:.2} ms (target <= 100.00 ms)",
        dir_path.display()
    );

    if !cfg!(debug_assertions) {
        assert!(
            warm_best_ms <= 100.0,
            "100k warm listing took {warm_best_ms:.2} ms, exceeding 100 ms target"
        );
    }
}
