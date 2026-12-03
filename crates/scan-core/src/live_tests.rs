//! Tests of keeping a scan up to date (see `live.rs`).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;

use super::*;
use crate::scanner::scan;

fn write(path: &Path, bytes: usize) {
    let mut f = fs::File::create(path).unwrap();
    f.write_all(&vec![3u8; bytes]).unwrap();
    f.sync_all().unwrap();
}

fn append(path: &Path, bytes: usize) {
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(&vec![4u8; bytes]).unwrap();
    f.sync_all().unwrap();
}

/// Makes folders look older than the scan, as on a real disk.
fn age(root: &Path) {
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            }
        }
        fs::File::open(&d).unwrap().set_modified(old).unwrap();
    }
}

fn sample() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for d in ["a/b/c", "a/keep", "big/x", "gone/deep", "same", "swap"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    for i in 0..10 {
        write(&root.join(format!("big/x/f{i}.bin")), 4096 * (i + 1));
    }
    write(&root.join("a/b/c/grow.log"), 10_000);
    write(&root.join("a/keep/k.txt"), 5_000);
    write(&root.join("a/keep/photo.jpg"), 70_000);
    write(&root.join("gone/deep/old.dat"), 50_000);
    write(&root.join("same/s.txt"), 3_000);
    write(&root.join("swap/thing"), 2_000);
    write(&root.join("top.txt"), 1_000);
    age(&root);
    (dir, root)
}

fn full(root: &Path) -> Tree {
    scan(root, &ScanOptions::default(), &Progress::new()).unwrap()
}

/// path → (kind, size, files below, file date).
fn summary(tree: &Tree) -> BTreeMap<PathBuf, (Kind, u64, u64, i64)> {
    let mut out = BTreeMap::new();
    let mut stack: Vec<NodeId> = vec![tree.root()];
    while let Some(id) = stack.pop() {
        let n = tree.get(id).unwrap();
        let mtime = if n.kind == Kind::Dir { 0 } else { n.mtime };
        out.insert(tree.path_of(id), (n.kind, n.size, n.items, mtime));
        stack.extend(n.children.iter().copied());
    }
    out
}

fn assert_same(got: &Tree, want: &Tree, what: &str) {
    let (got, want) = (summary(got), summary(want));
    let diff: Vec<_> = got
        .keys()
        .chain(want.keys())
        .filter(|k| got.get(*k) != want.get(*k))
        .map(|k| (k, got.get(k), want.get(k)))
        .collect();
    assert!(diff.is_empty(), "{what}: {diff:#?}");
}

/// Every folder is its own size plus its children, in bytes, files and
/// categories, and in fair shares; children are sorted and point back.
pub(crate) fn check_sizes(t: &Tree) {
    let mut stack = vec![t.root()];
    while let Some(d) = stack.pop() {
        let n = t.get(d).unwrap();
        let mut last = u64::MAX;
        for &c in &n.children {
            let child = t.get(c).expect("children are live");
            assert_eq!(child.parent, d);
            assert!(child.size <= last, "children of {d} sorted");
            last = child.size;
        }
        if n.kind != Kind::Dir {
            continue;
        }
        let size: u64 = n.children.iter().map(|&c| t.get(c).unwrap().size).sum();
        let items: u64 = n.children.iter().map(|&c| t.get(c).unwrap().items).sum();
        let own = n.size - size;
        assert_eq!(n.items, items, "files below {:?}", t.path_of(d));
        let cats: u64 = t.category_totals(d).iter().sum();
        let dirs_own: u64 = {
            let mut s = 0;
            t.for_each_descendant(d, |_, cn| {
                if cn.kind == Kind::Dir {
                    let below: u64 = cn.children.iter().map(|&x| t.get(x).unwrap().size).sum();
                    s += cn.size - below;
                }
            });
            s
        };
        assert_eq!(
            cats + own + dirs_own + t.hidden_below(d),
            n.size,
            "categories of {:?}",
            t.path_of(d)
        );
        let fair: u64 = n.children.iter().map(|&c| t.fair_size(c)).sum();
        assert_eq!(
            t.fair_size(d),
            fair + own,
            "fair shares of {:?}",
            t.path_of(d)
        );
        stack.extend_from_slice(&n.children);
    }
    let (overlap, _) = t.overlap();
    assert_eq!(t.fair_size(0), t.stats().size - overlap);
}

fn batch(dirty: &[PathBuf]) -> Batch {
    Batch {
        dirty: dirty.to_vec(),
        ..Default::default()
    }
}

#[test]
fn refresh_patches_changed_folders_and_keeps_ids() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (_dir, root) = sample();
    let mut tree = full(&root);
    let id = |t: &Tree, p: &str| t.find_path(&root.join(p)).unwrap();
    let keep = id(&tree, "a/keep/k.txt");
    let keep_dir = id(&tree, "a/keep");
    let grow = id(&tree, "a/b/c/grow.log");
    let same = id(&tree, "same");
    let big = id(&tree, "big/x/f3.bin");
    let last = tree.len() as NodeId;

    // Added, removed, grown, a new folder tree, a removed folder tree, a
    // file that became a folder, and a rename.
    append(&root.join("a/b/c/grow.log"), 100_000);
    write(&root.join("a/keep/new.txt"), 20_000);
    fs::remove_file(root.join("a/keep/photo.jpg")).unwrap();
    fs::create_dir_all(root.join("a/fresh/one/two")).unwrap();
    write(&root.join("a/fresh/one/two/n.bin"), 30_000);
    write(&root.join("a/fresh/x.mp4"), 8_000);
    fs::remove_dir_all(root.join("gone")).unwrap();
    fs::remove_file(root.join("swap/thing")).unwrap();
    fs::create_dir(root.join("swap/thing")).unwrap();
    write(&root.join("swap/thing/inside.txt"), 1_500);
    fs::rename(root.join("top.txt"), root.join("renamed.txt")).unwrap();

    let dirty = ["a/b/c", "a/keep", "a", "", "swap"].map(|p| root.join(p));
    let report = refresh(&mut tree, &batch(&dirty), &ScanOptions::default());
    assert!(report.changed_tree());
    assert!(report.retry.is_empty());
    assert_same(&tree, &full(&root), "refreshed");
    check_sizes(&tree);

    // Whatever stayed kept its id.
    assert_eq!(id(&tree, "a/keep/k.txt"), keep);
    assert_eq!(id(&tree, "a/keep"), keep_dir);
    assert_eq!(id(&tree, "a/b/c/grow.log"), grow);
    assert_eq!(id(&tree, "same"), same);
    assert_eq!(id(&tree, "big/x/f3.bin"), big);
    assert!(tree.get(grow).unwrap().size > 100_000);
    // New entries come after every old one; removed ones are gone.
    assert!(id(&tree, "a/fresh/one/two/n.bin") >= last);
    assert!(tree.find_path(&root.join("gone")).is_none());
    assert_eq!(tree.get(id(&tree, "swap/thing")).unwrap().kind, Kind::Dir);

    // Nothing changed: nothing to do, and the ids stay put.
    let len = tree.len();
    let again = refresh(&mut tree, &batch(&dirty), &ScanOptions::default());
    assert!(!again.changed_tree(), "{again:?}");
    assert_eq!(tree.len(), len);
}

#[test]
fn refreshed_scans_save_and_compare() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (_dir, root) = sample();
    let before = full(&root);
    let mut tree = full(&root);
    let scanned_at = tree.scanned_at();
    write(&root.join("same/more.bin"), 64_000);
    refresh(
        &mut tree,
        &batch(&[root.join("same")]),
        &ScanOptions::default(),
    );
    // The scan keeps its date: saving it again is no new scan (the app
    // keeps the previous scan for "Changes" then).
    assert_eq!(tree.scanned_at(), scanned_at);
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("scan.2ds");
    crate::store::save(&tree, &file, 0).unwrap();
    let loaded = crate::store::load(&file).unwrap();
    assert_same(&loaded, &tree, "saved");
    assert_eq!(loaded.scanned_at(), scanned_at);
    let cmp = tree.compare_with(&before);
    let more = tree.find_path(&root.join("same/more.bin")).unwrap();
    assert!(cmp.is_new(&tree, more));
    assert!(cmp.delta(&tree, 0).unwrap() >= 64_000);
}

#[test]
fn deep_changes_check_every_folder_below() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (_dir, root) = sample();
    let mut tree = full(&root);
    write(&root.join("a/b/c/added.txt"), 9_000);
    fs::remove_file(root.join("a/keep/k.txt")).unwrap();
    let plan = tree.refresh_plan(&Batch {
        deep: vec![root.join("a")],
        ..Default::default()
    });
    assert_eq!(plan.folders(), 4, "a, a/b, a/b/c, a/keep");
    let read = read(plan, &ScanOptions::default(), &Progress::new());
    // a/b did not change: it is only checked.
    assert_eq!(read.unchanged(), 1);
    tree.apply_refresh(read);
    assert_same(&tree, &full(&root), "deep");
    check_sizes(&tree);

    // Checking the whole scan finds everything too.
    write(&root.join("big/x/late.bin"), 12_000);
    refresh(
        &mut tree,
        &Batch::everything(&root),
        &ScanOptions::default(),
    );
    assert_same(&tree, &full(&root), "everything");
}

#[test]
fn vanished_folders_and_root() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (dir, root) = sample();
    let mut tree = full(&root);
    // A reported folder that no longer exists is taken out.
    fs::remove_dir_all(root.join("a/b")).unwrap();
    refresh(
        &mut tree,
        &batch(&[root.join("a/b/c")]),
        &ScanOptions::default(),
    );
    assert_same(&tree, &full(&root), "vanished");
    check_sizes(&tree);
    drop(dir);
    let report = refresh(
        &mut tree,
        &batch(std::slice::from_ref(&root)),
        &ScanOptions::default(),
    );
    assert!(report.root_gone);
}

#[test]
fn excluded_folders_stay_out() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (_dir, root) = sample();
    let opts = ScanOptions {
        excluded: vec![root.join("big")],
        ..Default::default()
    };
    let mut tree = scan(&root, &opts, &Progress::new()).unwrap();
    write(&root.join("big/x/ignored.bin"), 40_000);
    write(&root.join("added.txt"), 4_000);
    let plan = tree.refresh_plan(&batch(&[root.join("big/x"), root.clone()]));
    assert_eq!(plan.folders(), 1, "only the root");
    tree.apply_refresh(read(plan, &opts, &Progress::new()));
    let want = scan(&root, &opts, &Progress::new()).unwrap();
    assert_same(&tree, &want, "excluded");
}

#[test]
fn hidden_space_is_updated_in_place() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (_dir, root) = sample();
    let mut tree = full(&root);
    let size = tree.stats().size;
    let parts = [("VM".to_string(), 3_000_000)];
    tree.add_hidden_space(10_000_000, &parts);
    let rest = |t: &Tree| {
        t.get(0)
            .unwrap()
            .children
            .iter()
            .copied()
            .find(|&c| &*t.get(c).unwrap().name == crate::HIDDEN_SPACE)
    };
    let before = rest(&tree).unwrap();
    tree.set_hidden_space(12_000_000, &parts);
    assert_eq!(rest(&tree), Some(before), "same node");
    assert_eq!(tree.get(before).unwrap().size, 9_000_000);
    assert_eq!(tree.stats().size, size + 12_000_000);
    // A refresh of the root keeps hidden space where it is.
    write(&root.join("root.bin"), 5_000);
    refresh(
        &mut tree,
        &batch(std::slice::from_ref(&root)),
        &ScanOptions::default(),
    );
    assert_eq!(rest(&tree), Some(before));
    assert_eq!(tree.stats().hidden, 12_000_000);
    check_sizes(&tree);
    tree.set_hidden_space(0, &[]);
    assert_eq!(rest(&tree), None);
    assert_eq!(tree.stats().hidden, 0);
    check_sizes(&tree);
}

#[test]
fn history_mark_moves_forward_only() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    let (_dir, root) = sample();
    let mut tree = full(&root).with_history(Some(crate::HistoryMark {
        event_id: 100,
        volumes: vec![[1; 16]],
    }));
    write(&root.join("same/new.txt"), 100);
    refresh(
        &mut tree,
        &Batch {
            dirty: vec![root.join("same")],
            deep: Vec::new(),
            event_id: 250,
        },
        &ScanOptions::default(),
    );
    assert_eq!(tree.history().unwrap().event_id, 250);
    tree.advance_history(90);
    assert_eq!(tree.history().unwrap().event_id, 250);
}

fn ev(path: &str, flags: u32, id: u64) -> LiveEvent {
    LiveEvent {
        path: PathBuf::from(path),
        flags,
        id,
    }
}

/// The app's own writes (saved scans, the history's sync file) never start
/// a refresh, so saving a refreshed scan cannot loop.
#[test]
fn batcher_waits_for_quiet_and_ignores_passive_folders() {
    let root = Path::new("/r");
    let own = PathBuf::from("/r/Library/App/scans");
    let mut b = Batcher::new(root, vec![PathBuf::from("/r/Library/App")]);
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let (quiet, max) = (secs(2), secs(10));
    b.add(
        &[ev("/r/Library/App/scans", 0, 5), ev("/elsewhere", 0, 6)],
        t0,
    );
    assert!(!b.pending());
    assert_eq!(b.wait(t0, quiet, max), None);

    b.add(&[ev("/r/docs", 0, 7)], t0);
    assert!(b.pending());
    assert_eq!(b.wait(t0, quiet, max), Some(quiet));
    // Every new event puts the refresh off, up to the max wait.
    for s in 1..=9 {
        b.add(&[ev("/r/docs", 0, 7 + s)], t0 + secs(s));
    }
    assert_eq!(b.wait(t0 + secs(9), quiet, max), Some(secs(1)));
    assert_eq!(b.wait(t0 + secs(10), quiet, max), Some(Duration::ZERO));

    let batch = b.take();
    assert!(batch.dirty.contains(&own), "read along");
    assert!(batch.dirty.contains(&PathBuf::from("/r/docs")));
    assert_eq!(batch.event_id, 16);
    assert!(!b.pending());

    // Deep changes, and changes that cannot be followed.
    b.add(&[ev("/r/x", MUST_SCAN_SUBDIRS, 20)], t0);
    assert_eq!(b.take().deep, vec![PathBuf::from("/r/x")]);
    assert_eq!(b.replay_from(), 20);
    // A loss drops what was collected, and waits for quiet like changes do
    // (drops come in bursts).
    b.add(&[ev("/r/y", 0, 21), ev("/r", MUST_SCAN_SUBDIRS, 22)], t0);
    assert!(b.pending());
    assert_eq!(b.wait(t0, quiet, max), Some(quiet));
    b.add(&[ev("/r/z", 0, 23)], t0 + secs(1));
    assert_eq!(b.take_lost(), Some(Fallback::Dropped));
    assert_eq!(b.take_lost(), None);
    // The history is replayed from the last event handed out.
    assert_eq!(b.replay_from(), 20);
    assert_eq!(b.take().dirty, vec![PathBuf::from("/r/z")]);
    assert_eq!(b.replay_from(), 23);
    b.add(&[ev("", KERNEL_DROPPED, 24)], t0);
    assert_eq!(b.take_lost(), Some(Fallback::Dropped));
    b.add(&[ev("/", ROOT_CHANGED, 25)], t0);
    assert_eq!(b.take_lost(), Some(Fallback::RootChanged));
    let started = Batcher::new(root, Vec::new()).starting_at(99);
    assert_eq!(started.replay_from(), 99);
}

/// Real APFS clones (made with `cp -c`) stay counted once while files are
/// cloned, changed and removed between refreshes.
#[cfg(target_os = "macos")]
#[test]
fn clones_stay_counted_once() {
    // Writes files: keeps the change-history tests from running meanwhile.
    let _busy = crate::BUSY_FS.write().unwrap_or_else(|e| e.into_inner());
    use std::io::{Seek, SeekFrom};
    use std::process::Command;
    const MB: usize = 1024 * 1024;
    let clone = |from: &Path, to: &Path| {
        Command::new("cp")
            .arg("-c")
            .arg(from)
            .arg(to)
            .status()
            .is_ok_and(|s| s.success())
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for d in ["golden", "vm", "other"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let data: Vec<u8> = (0..8 * MB).map(|i| (i * 7 % 251) as u8).collect();
    fs::write(root.join("golden/base.img"), &data).unwrap();
    if !clone(&root.join("golden/base.img"), &root.join("vm/a.img")) {
        eprintln!("cp -c failed, skipped");
        return;
    }
    fs::write(root.join("other/plain.txt"), vec![5u8; 50_000]).unwrap();
    let opts = ScanOptions::default();
    let mut tree = scan(&root, &opts, &Progress::new()).unwrap();
    if tree.clone_entries().is_empty() {
        eprintln!("no clone information here (not APFS?), skipped");
        return;
    }
    assert!(!tree.extents.files.is_empty(), "the scan keeps its ranges");
    let a = tree.find_path(&root.join("vm/a.img")).unwrap();

    // A new exact clone and a changed one, in other folders.
    assert!(clone(
        &root.join("golden/base.img"),
        &root.join("other/b.img")
    ));
    assert!(clone(&root.join("golden/base.img"), &root.join("vm/c.img")));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .open(root.join("vm/c.img"))
        .unwrap();
    f.seek(SeekFrom::Start(0)).unwrap();
    f.write_all(&vec![9u8; 2 * MB]).unwrap();
    f.sync_all().unwrap();
    drop(f);

    let plan = tree.refresh_plan(&batch(&[root.join("other"), root.join("vm")]));
    let report = tree.apply_refresh(read(plan, &opts, &Progress::new()));
    assert!(report.clones_changed);
    check_sizes(&tree);
    let plan = tree.clone_plan().unwrap();
    // Only the changed clone is read; the exact ones use the cached ranges.
    assert_eq!(plan.to_map(), 1);
    tree.apply_clones(map_clones(plan, &Progress::new()).unwrap());
    check_sizes(&tree);
    assert_eq!(tree.find_path(&root.join("vm/a.img")), Some(a));

    let want = scan(&root, &opts, &Progress::new()).unwrap();
    assert_same(&tree, &want, "clones");
    assert_eq!(tree.overlap(), want.overlap());
    assert_eq!(tree.fair_size(0), want.fair_size(0));
    for p in ["golden", "vm", "other", "vm/c.img", "other/b.img"] {
        let (got, w) = (
            tree.find_path(&root.join(p)).unwrap(),
            want.find_path(&root.join(p)).unwrap(),
        );
        // Shares split bytes evenly; the leftover bytes of a split go to the
        // files with the lowest ids, which differ between the two trees.
        let (a, b) = (tree.fair_size(got), want.fair_size(w));
        assert!(a.abs_diff(b) <= 4, "{p}: {a} vs {b}");
    }

    // Removing a clone hands its blocks to the others.
    fs::remove_file(root.join("other/b.img")).unwrap();
    refresh(&mut tree, &batch(&[root.join("other")]), &opts);
    let want = scan(&root, &opts, &Progress::new()).unwrap();
    assert_eq!(tree.overlap(), want.overlap());
    assert_eq!(tree.fair_size(0), want.fair_size(0));
    check_sizes(&tree);

    // An exact clone next to its original is changed: it stops being one.
    assert!(clone(
        &root.join("golden/base.img"),
        &root.join("golden/a-twin.img")
    ));
    refresh(&mut tree, &batch(&[root.join("golden")]), &opts);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .open(root.join("golden/a-twin.img"))
        .unwrap();
    f.write_all(&vec![8u8; MB]).unwrap();
    f.sync_all().unwrap();
    drop(f);
    refresh(&mut tree, &batch(&[root.join("golden")]), &opts);
    let want = scan(&root, &opts, &Progress::new()).unwrap();
    assert_same(&tree, &want, "changed twin");
    assert_eq!(tree.overlap(), want.overlap());
    assert_eq!(tree.fair_size(0), want.fair_size(0));
    check_sizes(&tree);
}

/// Refreshes driven by the real change stream (FSEvents).
#[cfg(target_os = "macos")]
mod fsevents {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct Live {
        batcher: Arc<Mutex<Batcher>>,
        _watcher: Watcher,
    }

    fn watch(root: &Path, passive: Vec<PathBuf>) -> Live {
        let batcher = Arc::new(Mutex::new(Batcher::new(root, passive)));
        let sink = batcher.clone();
        let watcher = Watcher::start(root, None, Duration::from_millis(100), move |events| {
            sink.lock().unwrap().add(&events, Instant::now());
        })
        .expect("watcher starts");
        Live {
            batcher,
            _watcher: watcher,
        }
    }

    /// Waits until the batcher has something to do (at most `secs`).
    fn settle(live: &Live, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if live.batcher.lock().unwrap().pending() {
                // Let the rest of the changes arrive.
                std::thread::sleep(Duration::from_millis(500));
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn live_events_keep_a_scan_up_to_date() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let mut tree = full(&root);
        let live = watch(&root, Vec::new());
        std::thread::sleep(Duration::from_millis(300));
        live.batcher.lock().unwrap().take();

        fs::create_dir_all(root.join("downloads/set")).unwrap();
        write(&root.join("downloads/set/big.bin"), 3_000_000);
        fs::remove_dir_all(root.join("a/keep")).unwrap();
        append(&root.join("same/s.txt"), 70_000);
        assert!(settle(&live, 10), "no events");
        let batch = live.batcher.lock().unwrap().take();
        assert!(batch.event_id > 0);
        refresh(&mut tree, &batch, &ScanOptions::default());
        assert_same(&tree, &full(&root), "live");
        check_sizes(&tree);
    }

    /// Saving the refreshed scan into a passive folder inside the watched
    /// folder (as the app does when it watches the home folder) does not
    /// ask for another refresh.
    #[test]
    fn saving_the_scan_does_not_start_a_refresh() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let own = root.join("Library/App/scans");
        fs::create_dir_all(&own).unwrap();
        let tree = full(&root);
        let live = watch(&root, vec![root.join("Library/App")]);
        std::thread::sleep(Duration::from_millis(300));
        live.batcher.lock().unwrap().take();
        for i in 0..3 {
            crate::store::save(&tree, &own.join("scan.2ds"), i).unwrap();
        }
        assert!(!settle(&live, 2), "own writes started a refresh");
        // A change elsewhere does, and takes the passive folder along.
        write(&root.join("other.txt"), 100);
        assert!(settle(&live, 10));
        let batch = live.batcher.lock().unwrap().take();
        assert!(batch.dirty.iter().any(|p| p.starts_with(&own)), "{batch:?}");
    }

    /// Cloning a file that had no clones changes the source too; the system
    /// reports its folder, so it gets its clone information.
    #[test]
    fn first_clone_of_a_file_counts_once() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        fs::create_dir_all(root.join("src")).unwrap();
        write(&root.join("src/disk.img"), 4 * 1024 * 1024);
        let opts = ScanOptions::default();
        let mut tree = scan(&root, &opts, &Progress::new()).unwrap();
        let live = watch(&root, Vec::new());
        std::thread::sleep(Duration::from_millis(300));
        live.batcher.lock().unwrap().take();
        let ok = std::process::Command::new("cp")
            .arg("-c")
            .arg(root.join("src/disk.img"))
            .arg(root.join("same/disk copy.img"))
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        assert!(settle(&live, 10));
        let batch = live.batcher.lock().unwrap().take();
        assert!(batch.dirty.contains(&root.join("src")), "{batch:?}");
        refresh(&mut tree, &batch, &opts);
        check_sizes(&tree);
        let want = scan(&root, &opts, &Progress::new()).unwrap();
        assert_eq!(tree.overlap(), want.overlap());
        assert_eq!(tree.fair_size(0), want.fair_size(0));
    }

    /// When the live stream dropped events, the stored history still says
    /// which folders changed since the last batch.
    #[test]
    fn dropped_events_are_recovered_from_the_history() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let mut tree = full(&root);
        let since = Watcher::current_event_id().unwrap();
        fs::create_dir_all(root.join("new/inner")).unwrap();
        write(&root.join("new/inner/n.bin"), 40_000);
        fs::remove_file(root.join("a/keep/k.txt")).unwrap();
        append(&root.join("same/s.txt"), 9_000);
        let batch = recover(&root, since).expect("history readable");
        assert!(batch.event_id >= since);
        refresh(&mut tree, &batch, &ScanOptions::default());
        assert_same(&tree, &full(&root), "recovered");
        assert_eq!(recover(&root, 0).unwrap_err(), Fallback::NoMark);
    }

    /// Rewriting part of a file in place (no new entry in its folder) is
    /// reported for its folder too.
    #[test]
    fn writes_inside_a_file_are_reported() {
        use std::io::{Seek, SeekFrom};
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let live = watch(&root, Vec::new());
        std::thread::sleep(Duration::from_millis(300));
        live.batcher.lock().unwrap().take();
        let mut f = fs::OpenOptions::new()
            .write(true)
            .open(root.join("same/s.txt"))
            .unwrap();
        f.seek(SeekFrom::Start(100)).unwrap();
        f.write_all(&[9u8; 500]).unwrap();
        f.sync_all().unwrap();
        drop(f);
        assert!(settle(&live, 10), "no event");
        let batch = live.batcher.lock().unwrap().take();
        assert!(batch.dirty.contains(&root.join("same")), "{batch:?}");
    }
}
