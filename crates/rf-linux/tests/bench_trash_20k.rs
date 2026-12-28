//! Reproducible 20,000-file FreeDesktop Trash benchmark (`cargo test -p rf-linux --release --test bench_trash_20k -- --nocapture`).
//!
//! Uses an isolated temp Trash directory so `~/.local/share/Trash` is never touched.
//! Defaults to `/tmp` (`tmpfs`), override with `RF_BENCH_DIR=/path/to/disk/dir` for Btrfs/ext4.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use rf_linux::trash::LinuxTrash;
use rf_platform::PlatformTrash;

const FILE_COUNT: usize = 20_000;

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

fn create_empty_files(dir: &Path, count: usize) {
    (0..count).into_par_iter().for_each(|i| {
        let p = dir.join(format!("item_{i:05}.txt"));
        let _ = File::create(p).expect("create trash bench file");
    });
}

#[test]
fn bench_trash_20k_folder_and_individual_files() {
    let root = bench_root().join(format!("rf-linux-trash-20k-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create root");
    let _guard = TempBenchDir(root.clone());

    let trash = LinuxTrash::with_home_trash(root.join("Trash"));

    // 1. Trashing a single folder containing 20,000 files (O(1) rename)
    let folder = root.join("folder_20k");
    fs::create_dir_all(&folder).expect("create folder_20k");
    create_empty_files(&folder, FILE_COUNT);

    let t_folder = Instant::now();
    let folder_recs = trash.trash_items(&[folder.clone()], None).expect("trash 20k folder");
    let folder_ms = t_folder.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(folder_recs.len(), 1);
    assert!(!folder.exists());

    // 2. Trashing 20,000 individual files in parallel batch
    let indiv_dir = root.join("indiv_20k");
    fs::create_dir_all(&indiv_dir).expect("create indiv_20k");
    create_empty_files(&indiv_dir, FILE_COUNT);
    let indiv_paths: Vec<PathBuf> = (0..FILE_COUNT)
        .map(|i| indiv_dir.join(format!("item_{i:05}.txt")))
        .collect();

    let t_indiv = Instant::now();
    let indiv_recs = trash.trash_items(&indiv_paths, None).expect("trash 20k individual files");
    let indiv_ms = t_indiv.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(indiv_recs.len(), FILE_COUNT);

    let t_empty = Instant::now();
    trash.empty_trash().expect("empty isolated trash");
    let empty_ms = t_empty.elapsed().as_secs_f64() * 1000.0;

    println!(
        "rf-linux 20k trash bench (dir={}): folder_20k={folder_ms:.2} ms (target <= 50.00 ms), indiv_20k={indiv_ms:.2} ms, empty_all={empty_ms:.2} ms",
        root.display()
    );

    if !cfg!(debug_assertions) {
        assert!(
            folder_ms <= 50.0,
            "trashing 20k-file folder took {folder_ms:.2} ms, exceeding 50 ms target"
        );
    }
}
