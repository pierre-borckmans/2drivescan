//! Scanner benchmark.
//!
//!   cargo run --release -p scan-core --example bench -- <path> [--runs N] [--threads N] [--rescan]
//!   cargo run --release -p scan-core --example bench -- gen <dir> [--files N] [--seed S]
//!
//! The first form scans `<path>` N times (default 5), each run in a fresh
//! process so peak memory is measured per run, and prints the wall time,
//! files/s, peak RSS and node count of every run plus the median and spread.
//! With `--rescan` it first makes one full scan, saves it, and then times
//! rescans that reuse it (the saved scan is loaded in each run, untimed, as
//! the app does). Every run prints a fingerprint of the whole tree (names,
//! sizes, kinds, dates, categories per path), so two scanner versions can be
//! checked for identical results.
//!
//! Single runs, for A/B scripts (see `scripts/bench-ab.sh`):
//!   bench <path> --single [--threads N] [--previous FILE] [--save FILE] [--post] [--allocs] [--one-volume | --boot-volume]
//!
//! `ms` is the scan alone; `load_ms` (reading the previous scan) and
//! `drop_ms` (freeing it) are what the app adds around it before it reports
//! the scan as done. `--post` also times what follows in the app: hidden
//! space, the first view, saving, and loading the saved scan back.
//! `--allocs` counts heap allocations during the scan (slower; separate run).
//! `--one-volume` stays on the volume of `<path>` (Unix), as the app does.
//! `--boot-volume` scans `/` as the app does on macOS: the system and data
//! volumes, without other volumes and `/System/Volumes`.
//! When the scan found APFS clones, the line also has `overlap` (clone bytes
//! counted more than once; `~` when estimated), `estimate` (what the estimate
//! alone makes of it, without the mapped blocks), `clones_ms` (mapping where
//! clones share blocks, part of `ms`) and `live_bytes` (the live byte count,
//! which leaves shared bytes out).
//!
//! Mapping the clones of a saved scan again (files as they are now):
//!   bench clones <file.2ds> [--runs N]
//!
//! The ceiling, on macOS: the same parallel walk with nothing but
//! `getattrlistbulk` calls (same attributes, same threads) and no tree:
//!   bench <path> --raw [--threads N] [--min-attrs] [--openat [--known-count]]
//!
//! Saving and loading alone, on a saved scan:
//!   bench store <file.2ds> [--runs N]
//! `--min-attrs` asks only for names, devices and types; `--openat` opens
//! subfolders relative to their parent's descriptor; `--known-count` (with
//! `--openat`) also asks for each folder's entry count, skips empty folders
//! and the last, empty `getattrlistbulk` call.
//!
//! The second form writes a reproducible synthetic tree (default 1,000,000
//! files) with deep and wide folders (about 9 files per folder, as on a
//! typical startup disk), mixed extensions, small non-empty files
//! and some hard links.
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use scan_core::{scan, store, CloneInfo, CloneMark, Progress, ScanOptions, Tree};
use xxhash_rust::xxh3::xxh3_64;

struct Args {
    path: PathBuf,
    runs: usize,
    threads: usize,
    rescan: bool,
    /// Internal: run one measurement in this process.
    single: bool,
    /// Saved scan to reuse in a single rescan run.
    previous: Option<PathBuf>,
    /// Save the result of a single run here (to prepare `--previous`).
    save: Option<PathBuf>,
    post: bool,
    allocs: bool,
    raw: bool,
    min_attrs: bool,
    openat: bool,
    known_count: bool,
    one_volume: bool,
    boot_volume: bool,
}

fn parse() -> Args {
    let mut args = std::env::args().skip(1);
    let mut out = Args {
        path: PathBuf::from("."),
        runs: 5,
        threads: 0,
        rescan: false,
        single: false,
        previous: None,
        save: None,
        post: false,
        allocs: false,
        raw: false,
        min_attrs: false,
        openat: false,
        known_count: false,
        one_volume: false,
        boot_volume: false,
    };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--runs" => out.runs = args.next().and_then(|v| v.parse().ok()).expect("--runs N"),
            "--threads" => {
                out.threads = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--threads N")
            }
            "--rescan" => out.rescan = true,
            "--single" => out.single = true,
            "--previous" => out.previous = Some(args.next().expect("--previous FILE").into()),
            "--save" => out.save = Some(args.next().expect("--save FILE").into()),
            "--post" => out.post = true,
            "--allocs" => out.allocs = true,
            "--raw" => out.raw = true,
            "--min-attrs" => out.min_attrs = true,
            "--openat" => out.openat = true,
            "--known-count" => out.known_count = true,
            "--one-volume" => out.one_volume = true,
            "--boot-volume" => out.boot_volume = true,
            p => out.path = PathBuf::from(p),
        }
    }
    out
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("gen") {
        return generate();
    }
    if std::env::args().nth(1).as_deref() == Some("store") {
        return store_bench();
    }
    if std::env::args().nth(1).as_deref() == Some("clones") {
        return clones_bench();
    }
    let args = parse();
    let root = std::fs::canonicalize(&args.path).expect("path");
    if args.raw {
        return raw::run(&root, &args);
    }
    if args.single {
        return single(&root, &args);
    }

    let exe = std::env::current_exe().expect("own path");
    let mut base = vec![root.display().to_string(), "--single".into()];
    if args.threads > 0 {
        base.extend(["--threads".into(), args.threads.to_string()]);
    }
    let saved = std::env::temp_dir().join(format!("2drivescan-bench-{}.2ds", std::process::id()));
    if args.rescan {
        let t = Instant::now();
        let tree = scan(&root, &options(&args, None), &Progress::new()).expect("scan failed");
        store::save(&tree, &saved, 0).expect("save");
        eprintln!("previous scan: {} nodes in {:.2?}", tree.len(), t.elapsed());
        base.extend(["--previous".into(), saved.display().to_string()]);
    }

    let mut times = Vec::new();
    let mut rss = Vec::new();
    let mut prints = Vec::new();
    for run in 0..args.runs {
        let out = Command::new(&exe).args(&base).output().expect("run");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
        println!("run {}: {line}", run + 1);
        let field = |key: &str| -> String {
            line.split_whitespace()
                .find_map(|kv| kv.strip_prefix(key).map(str::to_string))
                .unwrap_or_default()
        };
        times.push(field("ms=").parse::<f64>().unwrap_or(0.0));
        rss.push(field("rss_mb=").parse::<f64>().unwrap_or(0.0));
        prints.push(field("fingerprint="));
    }
    let _ = std::fs::remove_file(&saved);
    prints.dedup();
    times.sort_by(f64::total_cmp);
    rss.sort_by(f64::total_cmp);
    let median = |v: &[f64]| v[v.len() / 2];
    println!(
        "{}: median {:.0} ms (min {:.0}, max {:.0}), peak RSS median {:.0} MB, fingerprints {}",
        if args.rescan { "rescan" } else { "fresh scan" },
        median(&times),
        times[0],
        times[times.len() - 1],
        median(&rss),
        if prints.len() == 1 {
            "identical"
        } else {
            "DIFFER"
        }
    );
}

fn options(args: &Args, previous: Option<Tree>) -> ScanOptions {
    #[cfg(unix)]
    let allowed_devices = args.one_volume.then(|| {
        use std::os::unix::fs::MetadataExt;
        vec![std::fs::metadata(&args.path).expect("path").dev()]
    });
    #[cfg(not(unix))]
    let allowed_devices = None;
    let mut opts = ScanOptions {
        threads: args.threads,
        previous: previous.map(Arc::new),
        allowed_devices,
        ..Default::default()
    };
    #[cfg(unix)]
    if args.boot_volume {
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &str| std::fs::metadata(p).ok().map(|m| m.dev());
        opts.allowed_devices = Some(
            ["/", "/System/Volumes/Data"]
                .into_iter()
                .filter_map(dev)
                .collect(),
        );
        opts.excluded = [
            "/System/Volumes",
            "/Volumes",
            "/dev",
            "/net",
            "/home",
            "/Network",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    }
    opts
}

fn single(root: &Path, args: &Args) {
    let t = Instant::now();
    let previous = args
        .previous
        .as_ref()
        .map(|p| store::load(p).expect("load previous scan"));
    let load_ms = ms(t);
    let progress = Progress::new();
    let mut opts = options(args, previous);
    COUNTING.store(args.allocs, Ordering::Relaxed);
    let t = Instant::now();
    let mut tree = scan(root, &opts, &progress).expect("scan failed");
    let elapsed = t.elapsed();
    COUNTING.store(false, Ordering::Relaxed);
    let t = Instant::now();
    opts.previous = None;
    let drop_ms = ms(t);
    let s = tree.stats();
    let mut line = format!(
        "ms={:.1} load_ms={load_ms:.1} drop_ms={drop_ms:.1} files={} dirs={} bytes={} nodes={} files_per_s={:.0} reused={} rss_mb={:.0}",
        elapsed.as_secs_f64() * 1000.0,
        s.files,
        s.dirs,
        s.size,
        tree.len(),
        s.files as f64 / elapsed.as_secs_f64(),
        progress.reused.load(Ordering::Relaxed),
        peak_rss() as f64 / 1e6,
    );
    if args.allocs {
        line += &format!(" allocs={}", ALLOCS.load(Ordering::Relaxed));
    }
    if s.overlap > 0 || tree.shared(tree.root()) > 0 {
        // What scanners before clone support counted: exact clones in one
        // folder at their full size too.
        let mut before = s.size;
        tree.for_each_descendant(tree.root(), |id, n| {
            if let Some(CloneInfo {
                mark: CloneMark::Of(k),
                ..
            }) = tree.clone_info(id)
            {
                before += tree.get(k).map_or(0, |k| k.size.saturating_sub(n.size));
            }
        });
        line += &format!(
            " before_bytes={before} shared={} overlap={}{} estimate={} clones_ms={} live_bytes={}",
            tree.shared(tree.root()),
            s.overlap,
            if s.overlap_estimated { "~" } else { "" },
            tree.estimated_overlap(),
            progress.measure_ms.load(Ordering::Relaxed),
            progress.bytes.load(Ordering::Relaxed)
        );
    }
    line += &format!(" fingerprint={:016x}", fingerprint(&tree));
    if args.post {
        let t = Instant::now();
        tree.add_hidden_space(1 << 30, &[("Other volume".into(), 1 << 29)]);
        let hidden_ms = ms(t);
        let t = Instant::now();
        let view = tree.view(tree.root(), 8, 0.5 / 360.0).expect("view");
        let view_ms = ms(t);
        let file = std::env::temp_dir().join(format!("2drivescan-post-{}.2ds", std::process::id()));
        let t = Instant::now();
        store::save(&tree, &file, 0).expect("save");
        let save_ms = ms(t);
        let mb = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
        let t = Instant::now();
        let back = store::load(&file).expect("load");
        let reload_ms = ms(t);
        let _ = std::fs::remove_file(&file);
        let t = Instant::now();
        drop(back);
        let free_ms = ms(t);
        line += &format!(
            " hidden_ms={hidden_ms:.1} view_ms={view_ms:.1} view_children={} save_ms={save_ms:.1} save_mb={mb:.1} reload_ms={reload_ms:.1} free_ms={free_ms:.1}",
            view.children.len()
        );
    }
    println!("{line}");
    if let Some(file) = &args.save {
        store::save(&tree, file, 0).expect("save");
    }
}

/// Times saving and loading a saved scan, alternately.
fn store_bench() {
    let mut args = std::env::args().skip(2);
    let file = PathBuf::from(args.next().expect("bench store <file.2ds> [--runs N]"));
    let mut runs = 5;
    if args.next().as_deref() == Some("--runs") {
        runs = args.next().and_then(|v| v.parse().ok()).expect("--runs N");
    }
    let tree = store::load(&file).expect("load");
    let out = std::env::temp_dir().join(format!("2drivescan-store-{}.2ds", std::process::id()));
    let (mut saves, mut loads) = (Vec::new(), Vec::new());
    for _ in 0..runs {
        let t = Instant::now();
        store::save(&tree, &out, 0).expect("save");
        saves.push(ms(t));
        let t = Instant::now();
        let back = store::load(&out).expect("load");
        loads.push(ms(t));
        assert_eq!(fingerprint(&back), fingerprint(&tree));
    }
    let _ = std::fs::remove_file(&out);
    saves.sort_by(f64::total_cmp);
    loads.sort_by(f64::total_cmp);
    // Removing a file that shares blocks works the clones' overlap out again.
    let mut tree = tree;
    let largest = tree.largest_files(tree.root(), 2000);
    let clone = largest
        .iter()
        .find(|h| tree.clone_info(h.id).is_some())
        .map(|h| h.id);
    let remove_ms = clone.map_or(0.0, |id| {
        let t = Instant::now();
        tree.remove(id);
        ms(t)
    });
    println!(
        "nodes={} save_ms={:.1} save_min={:.1} save_max={:.1} load_ms={:.1} load_min={:.1} load_max={:.1} remove_clone_ms={remove_ms:.1}",
        tree.len(),
        saves[runs / 2],
        saves[0],
        saves[runs - 1],
        loads[runs / 2],
        loads[0],
        loads[runs - 1]
    );
}

/// Maps where the clones of a saved scan share blocks, as a scan does when
/// it finishes, on the files as they are now.
fn clones_bench() {
    let mut args = std::env::args().skip(2);
    let file = PathBuf::from(args.next().expect("bench clones <file.2ds> [--runs N]"));
    let mut runs = 3;
    if args.next().as_deref() == Some("--runs") {
        runs = args.next().and_then(|v| v.parse().ok()).expect("--runs N");
    }
    let mut tree = store::load(&file).expect("load");
    let s = tree.stats();
    println!(
        "size={} overlap_as_saved={}{} estimate={}",
        s.size,
        s.overlap,
        if s.overlap_estimated { "~" } else { "" },
        tree.estimated_overlap()
    );
    // The scan pool of a fresh scan on macOS (see `default_threads`).
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(4, 8);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("pool");
    for _ in 0..runs {
        let progress = Progress::new();
        let t = Instant::now();
        assert!(pool.install(|| tree.map_clones(&progress)), "not mapped");
        let total_ms = ms(t);
        let (overlap, estimated) = tree.overlap();
        println!(
            "clones_ms={total_ms:.0} pieces={} overlap={overlap}{} counted_once={} rss_mb={:.0}",
            progress.clones_total.load(Ordering::Relaxed),
            if estimated { "~" } else { "" },
            tree.counted_once(tree.root()),
            peak_rss() as f64 / 1e6,
        );
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Counts heap allocations (including reallocations) while `COUNTING` is set.
struct CountingAlloc;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards every call to the system allocator unchanged.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Order-independent hash of every node and its path, plus a check that
/// children are sorted by size.
fn fingerprint(tree: &Tree) -> u64 {
    let mut sum = 0u64;
    let mut stack = vec![(tree.root(), 0u64)];
    while let Some((id, parent)) = stack.pop() {
        let n = tree.get(id).expect("node");
        let mut key = parent.to_le_bytes().to_vec();
        key.extend_from_slice(n.name.as_bytes());
        let path = xxh3_64(&key);
        let mut rec = path.to_le_bytes().to_vec();
        for v in [n.size, n.items, n.mtime as u64] {
            rec.extend_from_slice(&v.to_le_bytes());
        }
        rec.extend_from_slice(&[
            n.kind as u8,
            n.category as u8,
            n.complete as u8,
            n.unreadable as u8,
            n.children.len().min(255) as u8,
        ]);
        if let Some(cats) = &n.cats {
            for c in cats.iter() {
                rec.extend_from_slice(&c.to_le_bytes());
            }
        }
        sum = sum.wrapping_add(xxh3_64(&rec));
        let mut last = u64::MAX;
        for &c in &n.children {
            let size = tree.get(c).expect("child").size;
            assert!(size <= last, "children not sorted by size");
            last = size;
            stack.push((c, path));
        }
    }
    sum
}

/// Peak resident memory of this process, in bytes.
#[cfg(unix)]
fn peak_rss() -> u64 {
    // struct rusage: two timevals (16 bytes each on 64-bit) then 14 longs,
    // ru_maxrss first.
    #[repr(C)]
    struct Rusage {
        times: [i64; 4],
        longs: [i64; 14],
    }
    extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut ru = Rusage {
        times: [0; 4],
        longs: [0; 14],
    };
    // SAFETY: RUSAGE_SELF with a buffer of the size the kernel writes.
    if unsafe { getrusage(0, &mut ru) } != 0 {
        return 0;
    }
    let maxrss = ru.longs[0].max(0) as u64;
    // Bytes on macOS, kilobytes on Linux.
    if cfg!(target_os = "macos") {
        maxrss
    } else {
        maxrss * 1024
    }
}

#[cfg(not(unix))]
fn peak_rss() -> u64 {
    0
}

/// Small deterministic random number generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

const EXTENSIONS: &[&str] = &[
    "txt", "rs", "js", "json", "png", "jpg", "mp4", "mp3", "pdf", "zip", "dylib", "o", "h", "md",
    "plist", "", "html", "css", "py", "dat",
];

/// Writes a synthetic tree of about `--files` files.
fn generate() {
    let mut args = std::env::args().skip(2);
    let dir = PathBuf::from(args.next().expect("bench gen <dir> [--files N] [--seed S]"));
    let (mut files, mut seed) = (1_000_000u64, 42u64);
    while let Some(a) = args.next() {
        let v = args.next().and_then(|v| v.parse().ok());
        match a.as_str() {
            "--files" => files = v.expect("--files N"),
            "--seed" => seed = v.expect("--seed S"),
            _ => panic!("unknown argument {a}"),
        }
    }
    std::fs::create_dir_all(&dir).expect("create dir");
    let mut rng = Rng(seed.max(1));
    let t = Instant::now();
    let mut made = 0u64;
    let mut dirs = 0u64;
    let mut links = Vec::new();
    // Top level: a few projects, each a random tree. Folder shapes vary from
    // node_modules-like (many small folders) to photo-library-like (few
    // folders with thousands of files).
    let mut queue = vec![(dir.clone(), 0u32)];
    while made < files {
        let Some((folder, depth)) = queue.pop() else {
            queue.push((dir.join(format!("top-{dirs}")), 0));
            continue;
        };
        std::fs::create_dir_all(&folder).expect("mkdir");
        dirs += 1;
        let shape = rng.below(100);
        let count = match shape {
            0..=69 => rng.below(6),
            70..=96 => 5 + rng.below(16),
            97..=99 => 30 + rng.below(100),
            // One folder in a thousand holds 200 to 1,200 files.
            _ if rng.below(10) == 0 => 200 + rng.below(1000),
            _ => 30 + rng.below(100),
        }
        .min(files - made);
        for i in 0..count {
            let ext = EXTENSIONS[rng.below(EXTENSIONS.len() as u64) as usize];
            let name = if ext.is_empty() {
                format!("file_{i}")
            } else {
                format!("file_{i}_{:x}.{ext}", rng.below(1 << 20))
            };
            let path = folder.join(name);
            let mut f = std::fs::File::create(&path).expect("create file");
            // One in four files has content (one block on disk).
            if rng.below(4) == 0 {
                f.write_all(&[b'x'; 100]).expect("write");
            }
            if rng.below(2000) == 0 {
                links.push(path);
            }
        }
        made += count;
        let subdirs = if depth >= 12 {
            0
        } else {
            match rng.below(100) {
                0..=39 => 0,
                40..=79 => 1 + rng.below(3),
                80..=96 => 3 + rng.below(10),
                _ => 10 + rng.below(40),
            }
        };
        for s in 0..subdirs {
            queue.push((folder.join(format!("dir_{s}")), depth + 1));
        }
    }
    for (i, target) in links.iter().enumerate() {
        let _ = std::fs::hard_link(target, target.with_extension(format!("link{i}")));
    }
    println!(
        "wrote {made} files and {} hard links in {dirs} folders in {:.1?}",
        links.len(),
        t.elapsed()
    );
}

/// The ceiling: a parallel walk that only lists folders.
#[cfg(target_os = "macos")]
mod raw {
    use super::{ms, Args};
    use rayon::prelude::*;
    use std::cell::RefCell;
    use std::ffi::{c_char, c_void, CString};
    use std::fs::File;
    use std::os::raw::c_int;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    extern "C" {
        fn getattrlistbulk(
            dirfd: c_int,
            attr_list: *mut c_void,
            attr_buf: *mut c_void,
            attr_buf_size: usize,
            options: u64,
        ) -> c_int;
        fn openat(fd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    }

    thread_local! {
        static BUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; 256 * 1024]);
    }

    struct Counts {
        entries: AtomicU64,
        dirs: AtomicU64,
        failed: AtomicU64,
    }

    pub fn run(root: &Path, args: &Args) {
        let threads = if args.threads == 0 {
            // The scanner's default before tuning.
            (std::thread::available_parallelism().map_or(4, |n| n.get()) * 2).clamp(4, 32)
        } else {
            args.threads
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("pool");
        let counts = Counts {
            entries: AtomicU64::new(0),
            dirs: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        };
        let t = Instant::now();
        if args.openat {
            raise_fd_limit();
            let dir = File::open(root).expect("open root");
            let opts = Opts {
                min: args.min_attrs,
                count: args.known_count,
            };
            pool.install(|| visit_at(dir, &counts, opts, u32::MAX));
        } else {
            pool.install(|| visit(root.to_path_buf(), &counts, args.min_attrs));
        }
        let elapsed = ms(t);
        let entries = counts.entries.load(Ordering::Relaxed);
        println!(
            "ms={elapsed:.1} threads={threads} entries={entries} dirs={} failed={} entries_per_s={:.0}",
            counts.dirs.load(Ordering::Relaxed),
            counts.failed.load(Ordering::Relaxed),
            entries as f64 / elapsed * 1000.0
        );
    }

    fn visit(path: PathBuf, counts: &Counts, min: bool) {
        counts.dirs.fetch_add(1, Ordering::Relaxed);
        let Ok(dir) = File::open(&path) else { return };
        let mut subdirs = Vec::new();
        let opts = Opts { min, count: false };
        list(&dir, counts, opts, u32::MAX, |name, _| {
            subdirs.push(path.join(std::str::from_utf8(name).unwrap_or("?")))
        });
        drop(dir);
        subdirs.into_par_iter().for_each(|p| visit(p, counts, min));
    }

    /// Opens subfolders relative to their parent instead of by full path.
    /// With `count`, each folder's entry count comes with its parent's
    /// listing: empty folders are not opened and the final empty
    /// getattrlistbulk call is skipped.
    fn visit_at(dir: File, counts: &Counts, opts: Opts, expected: u32) {
        counts.dirs.fetch_add(1, Ordering::Relaxed);
        let mut subdirs = Vec::new();
        list(&dir, counts, opts, expected, |name, n| {
            subdirs.push((CString::new(name).expect("name"), n))
        });
        subdirs.into_par_iter().for_each(|(name, n)| {
            if opts.count && n == 0 {
                counts.dirs.fetch_add(1, Ordering::Relaxed);
                return;
            }
            // SAFETY: plain system call with a valid fd and C string.
            let fd = unsafe {
                openat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
                )
            };
            if fd >= 0 {
                // SAFETY: we own the new descriptor.
                let expected = if opts.count { n } else { u32::MAX };
                visit_at(unsafe { File::from_raw_fd(fd) }, counts, opts, expected);
            } else {
                counts.failed.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    /// Parents stay open while their subfolders are read.
    fn raise_fd_limit() {
        #[repr(C)]
        struct Rlimit {
            cur: u64,
            max: u64,
        }
        extern "C" {
            fn getrlimit(resource: c_int, rlp: *mut Rlimit) -> c_int;
            fn setrlimit(resource: c_int, rlp: *const Rlimit) -> c_int;
        }
        const RLIMIT_NOFILE: c_int = 8;
        let mut lim = Rlimit { cur: 0, max: 0 };
        // SAFETY: plain system calls with a valid struct.
        unsafe {
            if getrlimit(RLIMIT_NOFILE, &mut lim) == 0 {
                lim.cur = lim.max.min(10240);
                setrlimit(RLIMIT_NOFILE, &lim);
            }
        }
    }

    const O_RDONLY: c_int = 0;
    const O_NOFOLLOW: c_int = 0x100;
    const O_DIRECTORY: c_int = 0x100000;
    const O_CLOEXEC: c_int = 0x1000000;

    #[derive(Clone, Copy)]
    struct Opts {
        min: bool,
        count: bool,
    }

    fn list(
        dir: &File,
        counts: &Counts,
        opts: Opts,
        expected: u32,
        mut on_dir: impl FnMut(&[u8], u32),
    ) {
        let min = opts.min;
        let mut seen = 0u32;
        let mut attrs = AttrList {
            bitmapcount: 5,
            reserved: 0,
            // RETURNED_ATTRS | NAME | DEVID | OBJTYPE (| MODTIME | FILEID)
            commonattr: if min {
                0x8000_0000 | 0x1 | 0x2 | 0x8
            } else {
                0x8000_0000 | 0x1 | 0x2 | 0x8 | 0x400 | 0x0200_0000
            },
            volattr: 0,
            // ENTRYCOUNT
            dirattr: if opts.count { 0x2 } else { 0 },
            // LINKCOUNT | ALLOCSIZE
            fileattr: if min { 0 } else { 0x1 | 0x4 },
            forkattr: 0,
        };
        BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            while seen < expected {
                // SAFETY: both buffers outlive the call.
                let n = unsafe {
                    getattrlistbulk(
                        dir.as_raw_fd(),
                        (&mut attrs as *mut AttrList).cast(),
                        buf.as_mut_ptr().cast(),
                        buf.len(),
                        0,
                    )
                };
                if n <= 0 {
                    break;
                }
                let mut off = 0;
                for _ in 0..n {
                    let e = &buf[off..];
                    let word = |at: usize| u32::from_ne_bytes(e[at..at + 4].try_into().unwrap());
                    // Name reference at 24, device at 32, object type at 36.
                    if word(36) == 2 {
                        let start = 24 + word(24) as i32 as usize;
                        // Directory attributes follow the common ones.
                        let n = if opts.count {
                            word(if min { 40 } else { 64 })
                        } else {
                            0
                        };
                        on_dir(&e[start..start + word(28) as usize - 1], n);
                    }
                    off += word(0) as usize;
                }
                counts.entries.fetch_add(n as u64, Ordering::Relaxed);
                seen = seen.saturating_add(n as u32);
            }
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod raw {
    pub fn run(_root: &std::path::Path, _args: &super::Args) {
        eprintln!("--raw is macOS only");
    }
}
