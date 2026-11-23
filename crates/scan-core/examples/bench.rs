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
//!   bench <path> --single [--threads N] [--previous FILE] [--save FILE]
//!
//! The second form writes a reproducible synthetic tree (default 1,000,000
//! files) with deep and wide folders (about 9 files per folder, as on a
//! typical startup disk), mixed extensions, small non-empty files
//! and some hard links.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use scan_core::{scan, store, Progress, ScanOptions, Tree};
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
            p => out.path = PathBuf::from(p),
        }
    }
    out
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("gen") {
        return generate();
    }
    let args = parse();
    let root = std::fs::canonicalize(&args.path).expect("path");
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
    ScanOptions {
        threads: args.threads,
        previous: previous.map(Arc::new),
        ..Default::default()
    }
}

fn single(root: &Path, args: &Args) {
    let previous = args
        .previous
        .as_ref()
        .map(|p| store::load(p).expect("load previous scan"));
    let progress = Progress::new();
    let opts = options(args, previous);
    let t = Instant::now();
    let tree = scan(root, &opts, &progress).expect("scan failed");
    let elapsed = t.elapsed();
    let s = tree.stats();
    println!(
        "ms={:.1} files={} dirs={} bytes={} nodes={} files_per_s={:.0} reused={} rss_mb={:.0} fingerprint={:016x}",
        elapsed.as_secs_f64() * 1000.0,
        s.files,
        s.dirs,
        s.size,
        tree.len(),
        s.files as f64 / elapsed.as_secs_f64(),
        progress.reused.load(std::sync::atomic::Ordering::Relaxed),
        peak_rss() as f64 / 1e6,
        fingerprint(&tree),
    );
    if let Some(file) = &args.save {
        store::save(&tree, file, 0).expect("save");
    }
}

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
