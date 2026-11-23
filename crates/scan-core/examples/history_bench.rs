//! Compares rescans that check every folder's date with rescans that use the
//! file system's change history (macOS):
//!   cargo run --release -p scan-core --example history_bench -- /path [rounds]
//! Only reads `/path`; the saved scan goes to the temp folder.
use std::sync::Arc;
use std::time::Instant;

use scan_core::{history, scan, store, Progress, ScanOptions};

fn main() {
    let mut args = std::env::args().skip(1);
    let root = std::fs::canonicalize(args.next().unwrap_or_else(|| ".".into())).expect("path");
    let rounds: usize = args.next().and_then(|r| r.parse().ok()).unwrap_or(3);

    // Stay on the startup disk's volumes, as the app does.
    #[cfg(unix)]
    let base = {
        use std::os::unix::fs::MetadataExt;
        let devs = [
            root.as_path(),
            "/".as_ref(),
            "/System/Volumes/Data".as_ref(),
        ]
        .iter()
        .filter_map(|p: &&std::path::Path| std::fs::metadata(p).ok().map(|m| m.dev()))
        .collect();
        ScanOptions {
            allowed_devices: Some(devs),
            ..Default::default()
        }
    };
    #[cfg(not(unix))]
    let base = ScanOptions::default();
    let t = Instant::now();
    let tree = scan(&root, &base, &Progress::new()).expect("scan failed");
    let s = tree.stats();
    println!(
        "full scan: {} files, {} dirs in {:.2?} (history mark: {})",
        s.files,
        s.dirs,
        t.elapsed(),
        tree.history().is_some()
    );
    let file = std::env::temp_dir().join("2drivescan-history-bench.2ds");
    store::save(&tree, &file, 0).expect("save");
    drop(tree);
    let t = Instant::now();
    let previous = Arc::new(store::load(&file).expect("load"));
    println!("load saved scan: {:.2?}", t.elapsed());

    for round in 1..=rounds {
        // Checking every folder's date (what a rescan did before).
        let opts = ScanOptions {
            previous: Some(previous.clone()),
            ..base.clone()
        };
        let progress = Progress::new();
        let t = Instant::now();
        let checked = scan(&root, &opts, &progress).expect("rescan failed");
        let checked_time = t.elapsed();

        // Using the change history.
        let mut opts = ScanOptions {
            previous: Some(previous.clone()),
            ..base.clone()
        };
        let progress = Progress::new();
        let t = Instant::now();
        let prepared = history::prepare(&root, &mut opts);
        let prepare_time = t.elapsed();
        let tracked = scan(&root, &opts, &progress).expect("rescan failed");
        let tracked_time = t.elapsed();
        let (a, b) = (checked.stats(), tracked.stats());
        println!(
            "round {round}: dates {checked_time:.2?} | history {tracked_time:.2?} \
             (history read {prepare_time:.2?}, {prepared:?} changed folders, {} read) | \
             files {} vs {}, bytes {} vs {}",
            progress.snapshot().changed,
            a.files,
            b.files,
            a.size,
            b.size
        );
    }
    let _ = std::fs::remove_file(&file);

    if std::env::var_os("DIFF").is_some() {
        // Where a history rescan and a fresh full scan disagree, biggest first.
        let mut opts = ScanOptions {
            previous: Some(previous.clone()),
            ..base.clone()
        };
        let prepared = history::prepare(&root, &mut opts);
        let tracked = scan(&root, &opts, &Progress::new()).expect("rescan failed");
        let checked = scan(
            &root,
            &ScanOptions {
                previous: Some(previous.clone()),
                ..base.clone()
            },
            &Progress::new(),
        )
        .expect("rescan failed");
        let fresh = scan(&root, &base, &Progress::new()).expect("scan failed");
        println!("diff after {prepared:?}");
        for (name, tree) in [("history", &tracked), ("dates", &checked)] {
            let mut out = Vec::new();
            diff(tree, tree.root(), &fresh, fresh.root(), &mut out);
            out.sort_by_key(|(d, _)| -d.abs());
            let total: i64 = out.iter().map(|(d, _)| d).sum();
            println!(
                "{name}: {} entries differ from a full scan, {total} bytes",
                out.len()
            );
            for (d, p) in out.iter().take(10) {
                println!("  {d:>12} {p}");
            }
        }
    }
}

/// Entries whose size differs (fresh minus got), descending only into
/// folders that differ.
fn diff(
    got: &scan_core::Tree,
    g: scan_core::NodeId,
    want: &scan_core::Tree,
    w: scan_core::NodeId,
    out: &mut Vec<(i64, String)>,
) {
    use std::collections::HashMap;
    let kids = |t: &scan_core::Tree, id| -> HashMap<String, scan_core::NodeId> {
        t.get(id)
            .unwrap()
            .children
            .iter()
            .map(|&c| (t.get(c).unwrap().name.to_string(), c))
            .collect()
    };
    let (gk, wk) = (kids(got, g), kids(want, w));
    for (name, &wc) in &wk {
        let wn = want.get(wc).unwrap();
        match gk.get(name) {
            Some(&gc) => {
                let gn = got.get(gc).unwrap();
                if gn.size != wn.size {
                    if gn.is_dir() && wn.is_dir() {
                        let before = out.len();
                        diff(got, gc, want, wc, out);
                        if out.len() == before {
                            out.push((
                                wn.size as i64 - gn.size as i64,
                                format!("{} (own)", want.path_of(wc).display()),
                            ));
                        }
                    } else {
                        out.push((
                            wn.size as i64 - gn.size as i64,
                            want.path_of(wc).display().to_string(),
                        ));
                    }
                }
            }
            None => out.push((
                wn.size as i64,
                format!("{} (missing)", want.path_of(wc).display()),
            )),
        }
    }
    for (name, &gc) in &gk {
        if !wk.contains_key(name) {
            out.push((
                -(got.get(gc).unwrap().size as i64),
                format!("{} (extra)", got.path_of(gc).display()),
            ));
        }
    }
}
