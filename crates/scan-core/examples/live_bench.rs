//! Measures keeping a scan up to date (macOS): the CPU a watcher uses while
//! nothing happens, and the time and CPU of refreshes after typical changes,
//! each checked against a full scan.
//!   cargo run --release -p scan-core --example live_bench -- [--files N] [--idle S] [--watch PATH]
//! Builds its test folder in the temp folder and removes it afterwards.
//! `--watch PATH` only watches PATH (for example `/`) for `--idle` seconds
//! and reports the events that arrive and the CPU they cost.

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("live_bench needs macOS (FSEvents)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use scan_core::live::{self, Batch, Batcher, Watcher};
    use scan_core::{scan, Progress, ScanOptions, Tree};

    /// User + system CPU time of this process.
    fn cpu() -> Duration {
        // SAFETY: getrusage fills the struct it is given.
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
        let tv = |t: libc::timeval| {
            Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64)
        };
        tv(ru.ru_utime) + tv(ru.ru_stime)
    }

    fn arg(name: &str) -> Option<String> {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    }

    fn write(path: &Path, bytes: usize) {
        let mut f = fs::File::create(path).unwrap();
        f.write_all(&vec![7u8; bytes]).unwrap();
        if bytes > 1 << 20 {
            f.sync_all().unwrap();
        }
    }

    struct Live {
        batcher: Arc<Mutex<Batcher>>,
        events: Arc<Mutex<usize>>,
        _watcher: Watcher,
    }

    fn watch(root: &Path) -> Live {
        let start = Watcher::current_event_id().unwrap_or(0);
        let batcher = Arc::new(Mutex::new(
            Batcher::new(root, Vec::new()).starting_at(start),
        ));
        let events = Arc::new(Mutex::new(0usize));
        let (b, e) = (batcher.clone(), events.clone());
        let watcher = Watcher::start(root, None, Duration::from_millis(200), move |ev| {
            *e.lock().unwrap() += ev.len();
            b.lock().unwrap().add(&ev, Instant::now());
        })
        .expect("watcher");
        Live {
            batcher,
            events,
            _watcher: watcher,
        }
    }

    /// Waits for the changes to arrive and settle (500 ms without events).
    /// When the stream dropped events, the folders come from the stored
    /// history instead, as in the app.
    fn settle(live: &Live, root: &Path) -> Batch {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            let wait = live.batcher.lock().unwrap().wait(
                Instant::now(),
                Duration::from_millis(500),
                Duration::from_secs(10),
            );
            if wait == Some(Duration::ZERO) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut b = live.batcher.lock().unwrap();
        let (lost, since) = (b.take_lost(), b.replay_from());
        let mut batch = b.take();
        drop(b);
        if let Some(why) = lost {
            let t = Instant::now();
            match live::recover(root, since) {
                Ok(r) => {
                    println!(
                        "  (events dropped: {why:?}; {} folders from the stored history in {:.1?})",
                        r.dirty.len() + r.deep.len(),
                        t.elapsed()
                    );
                    batch.dirty.extend(r.dirty);
                    batch.deep.extend(r.deep);
                    batch.event_id = batch.event_id.max(r.event_id);
                }
                Err(e) => {
                    println!("  (events dropped: {why:?}; history: {e:?}; checking every folder)");
                    batch = Batch::everything(root);
                }
            }
        }
        batch
    }

    /// Refreshes `tree` with what the watcher reported and compares it with
    /// a full scan. Prints wall time, CPU time and what changed.
    fn step(name: &str, live: &Live, tree: &mut Tree, root: &Path, opts: &ScanOptions) {
        // Every event of the change is in (the system delivers them with a
        // delay); the app would refresh again for late ones.
        std::thread::sleep(Duration::from_millis(1500));
        let batch = settle(live, root);
        let (c0, t0) = (cpu(), Instant::now());
        let progress = Progress::new();
        let plan = tree.refresh_plan(&batch);
        let read = live::read(plan, opts, &progress);
        let folders = read.folders();
        let report = tree.apply_refresh(read);
        let patched = t0.elapsed();
        let mut mapped = None;
        if report.clones_changed {
            if let Some(plan) = tree.clone_plan() {
                let n = plan.to_map();
                if let Some(m) = live::map_clones(plan, &progress) {
                    tree.apply_clones(m);
                }
                mapped = Some(n);
            }
        }
        tree.advance_history(batch.event_id);
        let (wall, cpu_used) = (t0.elapsed(), cpu() - c0);
        let want = scan(root, opts, &Progress::new()).unwrap();
        let same = tree.stats().size == want.stats().size
            && tree.stats().files == want.stats().files
            && tree.fair_size(0) == want.fair_size(0)
            && tree.overlap() == want.overlap();
        println!(
            "{name:<34} {:>5} folders reported, {folders:>5} read, +{} -{} ~{} | wall {:>7.1} ms (patch {:>6.1} ms) | cpu {:>7.1} ms{} | {}",
            batch.dirty.len() + batch.deep.len(),
            report.added,
            report.removed,
            report.changed,
            wall.as_secs_f64() * 1e3,
            patched.as_secs_f64() * 1e3,
            cpu_used.as_secs_f64() * 1e3,
            mapped.map_or(String::new(), |n| format!(", {n} clone files mapped")),
            if same { "matches a full scan" } else { "DIFFERS from a full scan" },
        );
        if !same {
            println!(
                "  refreshed: size {} files {} fair {} overlap {:?}\n  full scan: size {} files {} fair {} overlap {:?}",
                tree.stats().size,
                tree.stats().files,
                tree.fair_size(0),
                tree.overlap(),
                want.stats().size,
                want.stats().files,
                want.fair_size(0),
                want.overlap()
            );
        }
    }

    fn clone(from: &Path, to: &Path) -> bool {
        Command::new("cp")
            .arg("-c")
            .arg(from)
            .arg(to)
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Only watches `path` and reports what arrives.
    fn watch_only(path: &Path, idle: u64) {
        let live = watch(path);
        let (c0, t0) = (cpu(), Instant::now());
        std::thread::sleep(Duration::from_secs(idle));
        let (wall, used) = (t0.elapsed(), cpu() - c0);
        let events = *live.events.lock().unwrap();
        let batch = live.batcher.lock().unwrap().take();
        println!(
            "watching {} for {:.0} s: {events} events, {} folders, cpu {:.1} ms ({:.3}% of one core)",
            path.display(),
            wall.as_secs_f64(),
            batch.dirty.len() + batch.deep.len(),
            used.as_secs_f64() * 1e3,
            used.as_secs_f64() / wall.as_secs_f64() * 100.0,
        );
    }

    pub fn main() {
        let idle: u64 = arg("--idle").and_then(|v| v.parse().ok()).unwrap_or(10);
        if let Some(path) = arg("--watch") {
            watch_only(&fs::canonicalize(path).expect("path"), idle);
            return;
        }
        let files: usize = arg("--files")
            .and_then(|v| v.parse().ok())
            .unwrap_or(100_000);
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = dir.path().canonicalize().unwrap();
        let t = Instant::now();
        // The base tree: `files` small files, 10 per folder, 100 folders per
        // parent folder.
        for i in 0..files {
            let folder = root.join(format!("base/p{}/d{}", i / 1000, i / 10));
            if i % 10 == 0 {
                fs::create_dir_all(&folder).unwrap();
            }
            write(&folder.join(format!("f{i}.txt")), 1000 + (i % 7) * 900);
        }
        // Clones: a 64 MB image, two exact clones and a changed one.
        fs::create_dir_all(root.join("vm")).unwrap();
        let image: Vec<u8> = (0..64 << 20).map(|i: usize| (i * 31 % 251) as u8).collect();
        fs::write(root.join("vm/golden.img"), &image).unwrap();
        let clones = clone(&root.join("vm/golden.img"), &root.join("vm/a.img"))
            && clone(&root.join("vm/golden.img"), &root.join("base/b.img"))
            && clone(&root.join("vm/golden.img"), &root.join("vm/changed.img"));
        if clones {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .open(root.join("vm/changed.img"))
                .unwrap();
            f.write_all(&vec![1u8; 8 << 20]).unwrap();
        }
        println!("test folder: {files} files in {:.1?}", t.elapsed());

        let opts = ScanOptions::default();
        let t = Instant::now();
        let mut tree = scan(&root, &opts, &Progress::new()).unwrap();
        println!(
            "full scan: {} files, {} nodes in {:.1?}",
            tree.stats().files,
            tree.len(),
            t.elapsed()
        );
        // For comparison: what a rescan with the previous scan costs (the
        // Rescan button without the change history).
        let previous = Arc::new(scan(&root, &opts, &Progress::new()).unwrap());
        let (c0, t0) = (cpu(), Instant::now());
        let rescan = ScanOptions {
            previous: Some(previous),
            ..Default::default()
        };
        scan(&root, &rescan, &Progress::new()).unwrap();
        println!(
            "rescan with the previous scan: wall {:.1} ms, cpu {:.1} ms",
            t0.elapsed().as_secs_f64() * 1e3,
            (cpu() - c0).as_secs_f64() * 1e3
        );

        let live = watch(&root);
        std::thread::sleep(Duration::from_millis(500));
        live.batcher.lock().unwrap().take();

        // Idle: nothing changes in the folder.
        let (c0, t0) = (cpu(), Instant::now());
        std::thread::sleep(Duration::from_secs(idle));
        let used = cpu() - c0;
        println!(
            "idle with the watcher on for {:.0} s: cpu {:.2} ms, {} events",
            t0.elapsed().as_secs_f64(),
            used.as_secs_f64() * 1e3,
            *live.events.lock().unwrap()
        );

        fs::create_dir_all(root.join("downloads")).unwrap();
        write(&root.join("downloads/large.bin"), 1 << 30);
        step("1 GiB file created", &live, &mut tree, &root, &opts);
        fs::remove_file(root.join("downloads/large.bin")).unwrap();
        step("1 GiB file deleted", &live, &mut tree, &root, &opts);

        let small = root.join("downloads/many");
        fs::create_dir_all(&small).unwrap();
        for i in 0..10_000 {
            write(&small.join(format!("s{i}.txt")), 2_000);
        }
        step(
            "folder of 10k files created",
            &live,
            &mut tree,
            &root,
            &opts,
        );
        fs::remove_dir_all(&small).unwrap();
        step(
            "folder of 10k files deleted",
            &live,
            &mut tree,
            &root,
            &opts,
        );

        if clones {
            clone(&root.join("vm/golden.img"), &root.join("downloads/c.img"));
            step("exact clone added", &live, &mut tree, &root, &opts);
            let mut f = fs::OpenOptions::new()
                .write(true)
                .open(root.join("vm/a.img"))
                .unwrap();
            f.write_all(&vec![2u8; 4 << 20]).unwrap();
            f.sync_all().unwrap();
            drop(f);
            step(
                "clone changed (4 MB rewritten)",
                &live,
                &mut tree,
                &root,
                &opts,
            );
            fs::remove_file(root.join("downloads/c.img")).unwrap();
            step("clone deleted", &live, &mut tree, &root, &opts);
        }

        // Checking every folder (after the change stream lost track).
        write(&root.join("base/late.txt"), 5_000);
        let _ = settle(&live, &root);
        let (c0, t0) = (cpu(), Instant::now());
        live::refresh(&mut tree, &Batch::everything(&root), &opts);
        println!(
            "full check of every folder: wall {:.1} ms, cpu {:.1} ms",
            t0.elapsed().as_secs_f64() * 1e3,
            (cpu() - c0).as_secs_f64() * 1e3
        );
    }
}
