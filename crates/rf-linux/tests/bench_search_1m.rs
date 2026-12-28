//! Reproducible 1,000,000-entry indexed name search benchmark (`cargo test -p rf-linux --release --test bench_search_1m -- --nocapture`).
//!
//! Measures memory compactness (bytes/entry) and cold/warm query latency across 1,000,000 entries
//! for both single-token and multi-token queries (target <= 0.40 s / 400 ms).

use std::path::PathBuf;
use std::time::Instant;

use rf_linux::nameindex::{IndexConfig, NameIndex, SearchOptions};

const TOTAL_ENTRIES: usize = 1_000_000;
const DIR_COUNT: usize = 5_000;
const FILES_PER_DIR: usize = TOTAL_ENTRIES / DIR_COUNT;

const COMMON_NAMES: &[&str] = &[
    "Cargo.toml",
    "lib.rs",
    "main.rs",
    "mod.rs",
    "README.md",
    "index.ts",
    "styles.css",
    "config.json",
    "package.json",
    "Makefile",
    "utils.rs",
    "tests.rs",
    "handler.rs",
    "watcher.rs",
    "transfer.rs",
    "portal.rs",
    "hyprland.conf",
    "waybar.css",
    "alacritty.toml",
    "notes.txt",
];

#[test]
fn bench_search_1m_entries() {
    let root = PathBuf::from("/home/user/workspace");
    let mut idx = NameIndex::new(root.clone(), IndexConfig::default());
    idx.reserve(TOTAL_ENTRIES);

    let t_build = Instant::now();
    for d in 0..DIR_COUNT {
        let dir = root.join(format!("proj_{:02}/sub_{:04}", d / 100, d));
        let dir_id = idx.intern_dir(dir);
        for f in 0..FILES_PER_DIR {
            // Mix realistic repeated project filenames (~90%) with unique filenames (~10%)
            let name_buf;
            let name = if d == 4242 && f == 77 {
                "rusty_omarchy_cargo_target.rs"
            } else if d == 1234 && f == 88 {
                "rustyfiles_wayland_hyprland.conf"
            } else if f < COMMON_NAMES.len() {
                COMMON_NAMES[f]
            } else if f % 7 == 0 {
                name_buf = format!("asset_{}_{}.png", d % 250, f);
                &name_buf
            } else {
                let prefix = COMMON_NAMES[f % COMMON_NAMES.len()];
                name_buf = format!("mod_{}_{}", f, prefix);
                &name_buf
            };
            idx.push_entry_in_dir(dir_id, name, false, false, false, false);
        }
    }
    let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(idx.active_len(), TOTAL_ENTRIES);

    let mem_bytes = idx.estimated_memory_bytes();
    let mem_mib = mem_bytes as f64 / (1024.0 * 1024.0);
    let bytes_per_entry = mem_bytes as f64 / TOTAL_ENTRIES as f64;

    // Cold single-token query
    let t_cold = Instant::now();
    let cold_res = idx.search(&SearchOptions {
        query: "omarchy",
        under: None,
        include_hidden: true,
        max_results: 20,
        cancel: None,
    });
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cold_res.hits.len(), 1);
    assert_eq!(cold_res.hits[0].name, "rusty_omarchy_cargo_target.rs");

    // Warm single-token & multi-token queries (best of 5)
    let mut warm_single_best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let res = idx.search(&SearchOptions {
            query: "Cargo.toml",
            under: None,
            include_hidden: true,
            max_results: 50,
            cancel: None,
        });
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res.hits.len(), 50);
        warm_single_best = warm_single_best.min(ms);
    }

    let mut warm_multi_best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let res = idx.search(&SearchOptions {
            query: "rusty cargo",
            under: None,
            include_hidden: true,
            max_results: 20,
            cancel: None,
        });
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].name, "rusty_omarchy_cargo_target.rs");
        warm_multi_best = warm_multi_best.min(ms);
    }

    println!(
        "rf-linux 1M search bench: entries={}, unique_names={}, dirs={}, mem={mem_mib:.2} MiB ({bytes_per_entry:.1} B/entry), build={build_ms:.1} ms, cold={cold_ms:.2} ms, warm_single={warm_single_best:.2} ms, warm_multi={warm_multi_best:.2} ms (target <= 400.00 ms)",
        idx.active_len(),
        idx.unique_names_len(),
        idx.dirs_len(),
    );

    if !cfg!(debug_assertions) {
        assert!(cold_ms <= 400.0, "cold query took {cold_ms:.2} ms (> 400 ms)");
        assert!(warm_single_best <= 400.0, "warm single query took {warm_single_best:.2} ms (> 400 ms)");
        assert!(warm_multi_best <= 400.0, "warm multi query took {warm_multi_best:.2} ms (> 400 ms)");
    }
}
