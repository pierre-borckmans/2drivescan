//! Tests for APFS clone accounting: shared bytes, exact clones in one
//! folder, the overlap of clones counted more than once, saving and loading.

use std::path::{Path, PathBuf};

use crate::category::{Category, CATEGORY_COUNT};
use crate::store;
use crate::tree::{dominant, CloneInfo, CloneMark, IdMap, Kind, Node, NodeId, Tree, NO_PARENT};

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * MB;

/// A tree made of files at the given paths ("a/b/c.img"), with folders made
/// on the way; sizes add up and children are sorted like a scan's.
fn tree_of(files: &[(&str, u64)]) -> Tree {
    let mut nodes = vec![dir_node("", NO_PARENT)];
    for &(path, size) in files {
        let parts: Vec<&str> = path.split('/').collect();
        let mut cur: NodeId = 0;
        for part in &parts[..parts.len() - 1] {
            let found = nodes[cur as usize]
                .children
                .iter()
                .copied()
                .find(|&c| &*nodes[c as usize].name == *part);
            cur = match found {
                Some(c) => c,
                None => {
                    let id = nodes.len() as NodeId;
                    nodes.push(dir_node(part, cur));
                    nodes[cur as usize].children.push(id);
                    id
                }
            };
        }
        let id = nodes.len() as NodeId;
        nodes.push(Node {
            name: (*parts.last().unwrap()).into(),
            size,
            items: 1,
            parent: cur,
            kind: Kind::File,
            category: Category::Other,
            unreadable: false,
            removed: false,
            complete: true,
            mtime: 1,
            children: Vec::new(),
            cats: None,
        });
        nodes[cur as usize].children.push(id);
        let mut up = cur;
        while up != NO_PARENT {
            let n = &mut nodes[up as usize];
            n.size += size;
            n.items += 1;
            n.cats.as_mut().unwrap()[Category::Other.index()] += size;
            n.category = dominant(n.cats.as_ref().unwrap());
            up = n.parent;
        }
    }
    for i in 0..nodes.len() {
        let mut kids = std::mem::take(&mut nodes[i].children);
        kids.sort_by_key(|&c| std::cmp::Reverse(nodes[c as usize].size));
        nodes[i].children = kids;
    }
    Tree::from_nodes(PathBuf::from("/scan"), nodes, 0, 1, true).with_meta(true, Vec::new())
}

fn dir_node(name: &str, parent: NodeId) -> Node {
    Node {
        name: name.into(),
        size: 0,
        items: 0,
        parent,
        kind: Kind::Dir,
        category: Category::Other,
        unreadable: false,
        removed: false,
        complete: true,
        mtime: 1,
        children: Vec::new(),
        cats: Some(Box::new([0; CATEGORY_COUNT])),
    }
}

fn id(tree: &Tree, path: &str) -> NodeId {
    if path.is_empty() {
        return 0;
    }
    tree.find_path(&Path::new("/scan").join(path))
        .unwrap_or_else(|| panic!("{path} not found"))
}

fn info(shared: u64, mark: CloneMark, clone_id: u64, len: u64, all: bool) -> CloneInfo {
    CloneInfo {
        shared,
        mark,
        id: clone_id,
        len,
        all,
    }
}

fn with(tree: Tree, entries: &[(&str, CloneInfo)]) -> Tree {
    let map: IdMap<CloneInfo> = entries
        .iter()
        .map(|&(path, info)| (id(&tree, path), info))
        .collect();
    tree.with_clones(map)
}

#[test]
fn shared_bytes_add_up_and_follow_removals() {
    let tree = tree_of(&[("a/x.img", 100), ("a/plain", 10), ("b/y.img", 50)]);
    let mut tree = with(
        tree,
        &[
            ("a/x.img", info(60, CloneMark::None, 1, 100, false)),
            ("b/y.img", info(50, CloneMark::None, 2, 50, true)),
        ],
    );
    let (x, a, b) = (id(&tree, "a/x.img"), id(&tree, "a"), id(&tree, "b"));
    assert_eq!(tree.shared(0), 110);
    assert_eq!(tree.shared(a), 60);
    assert_eq!(tree.shared(x), 60);
    assert_eq!(tree.reclaimable(x), 40);
    assert_eq!(tree.reclaimable(a), 50);
    assert_eq!(tree.reclaimable(b), 0);
    let view = tree.view(0, 2, 0.0).unwrap();
    assert_eq!(view.shared, 110);

    assert_eq!(tree.remove(x), Some(100));
    assert_eq!(tree.shared(0), 50);
    assert_eq!(tree.shared(a), 0);
    assert_eq!(tree.reclaimable(a), 10);
    tree.remove(b);
    assert_eq!(tree.shared(0), 0);
}

#[test]
fn removing_the_original_of_exact_clones_hands_its_size_on() {
    let tree = tree_of(&[("d/golden", 64), ("d/c1", 0), ("d/c2", 0)]);
    let tree = {
        let g = id(&tree, "d/golden");
        let all = |mark| info(0, mark, 9, 64, true);
        let map: IdMap<CloneInfo> = [
            (g, all(CloneMark::Copies(2))),
            (id(&tree, "d/c1"), all(CloneMark::Of(g))),
            (id(&tree, "d/c2"), all(CloneMark::Of(g))),
        ]
        .into_iter()
        .collect();
        tree.with_clones(map)
    };
    let mut tree = tree;
    let (g, c1, c2, d) = (
        id(&tree, "d/golden"),
        id(&tree, "d/c1"),
        id(&tree, "d/c2"),
        id(&tree, "d"),
    );
    // The original frees nothing on its own while its clones stay.
    assert_eq!(tree.reclaimable(g), 0);
    assert_eq!(tree.reclaimable(d), 64);
    let leaf = tree.list_children(d, 10);
    assert_eq!(leaf[0].clones, 2);
    assert_eq!(leaf[1].clone_of.as_deref(), Some("golden"));

    assert_eq!(tree.remove(g), Some(0));
    assert_eq!(tree.get(c1).unwrap().size, 64);
    assert_eq!(tree.get(d).unwrap().size, 64);
    assert_eq!(tree.clone_info(c1).unwrap().mark, CloneMark::Copies(1));
    assert_eq!(tree.clone_info(c2).unwrap().mark, CloneMark::Of(c1));
    assert_eq!(tree.list_children(d, 10)[0].id, c1 as i64);

    // Removing a clone leaves the original with one clone less.
    assert_eq!(tree.remove(c2), Some(0));
    assert_eq!(tree.clone_info(c1).unwrap().mark, CloneMark::None);
    assert_eq!(tree.reclaimable(c1), 64);
    assert_eq!(tree.remove(c1), Some(64));
    assert_eq!(tree.get(0).unwrap().size, 0);
}

#[test]
fn exact_clones_in_different_folders_count_once() {
    let tree = tree_of(&[("a/golden", 64 * MB), ("b/clone", 64 * MB), ("c/other", MB)]);
    let all = info(64 * MB, CloneMark::None, 7, 64 * MB, true);
    let mut tree = with(tree, &[("a/golden", all), ("b/clone", all)]);
    let (a, b) = (id(&tree, "a"), id(&tree, "b"));
    assert_eq!(tree.overlap(), (64 * MB, false));
    assert_eq!(tree.stats().overlap, 64 * MB);
    assert_eq!(tree.overlap_below(0), 64 * MB);
    assert_eq!(tree.overlap_below(a), 0);
    assert_eq!(tree.counted_once(0), 65 * MB);
    assert_eq!(tree.view(0, 1, 0.0).unwrap().overlap, 64 * MB);
    // Either folder alone frees nothing; both together free one copy.
    assert_eq!(tree.reclaimable(a), 0);
    assert_eq!(tree.reclaimable(b), 0);
    assert_eq!(tree.reclaimable(0), 65 * MB);

    tree.remove(b);
    assert_eq!(tree.overlap(), (0, false));
    assert_eq!(tree.counted_once(0), 65 * MB);
}

#[test]
fn changed_clones_of_one_size_are_estimated() {
    // A golden image and five clones of it that were changed afterwards: each
    // shares most of its blocks, macOS does not say with which file.
    let mut files = vec![("vm/golden.img".to_string(), 64 * MB)];
    for i in 1..=5 {
        files.push((format!("vm/clone{i}.img"), 64 * MB));
    }
    files.push(("small/a".to_string(), 100_000));
    files.push(("small/b".to_string(), 100_000));
    let spec: Vec<(&str, u64)> = files.iter().map(|(p, s)| (p.as_str(), *s)).collect();
    let tree = tree_of(&spec);
    let shared = [56, 50, 48, 60, 40, 52].map(|m| m * MB);
    let mut entries: Vec<(String, CloneInfo)> = files[..6]
        .iter()
        .zip(shared)
        .enumerate()
        .map(|(i, ((p, _), s))| {
            (
                p.clone(),
                info(s, CloneMark::None, 100 + i as u64, 64 * MB, false),
            )
        })
        .collect();
    // Small files of the same length are not taken as clones of each other.
    for p in ["small/a", "small/b"] {
        entries.push((p.into(), info(90_000, CloneMark::None, 3, 100_000, false)));
    }
    let refs: Vec<(&str, CloneInfo)> = entries.iter().map(|(p, i)| (p.as_str(), *i)).collect();
    let tree = with(tree, &refs);
    let sum: u64 = shared.iter().sum();
    let max = *shared.iter().max().unwrap();
    assert_eq!(tree.overlap(), (sum - max, true));
    let vm = id(&tree, "vm");
    assert_eq!(tree.overlap_below(vm), sum - max);
    assert_eq!(tree.overlap_below(id(&tree, "small")), 0);
    // The folder frees what it takes counted once.
    assert_eq!(tree.reclaimable(vm), 6 * 64 * MB - (sum - max));
}

#[test]
fn grown_disk_images_are_grouped_by_name() {
    // VM disk images cloned from one golden image grow after cloning, so
    // their lengths differ; their name stays.
    let tree = tree_of(&[
        ("golden/image.asif", 15 * GB),
        ("clones/a/image.asif", 13 * GB),
        ("clones/b/image.asif", 11 * GB),
        ("other/notes.img", 2 * GB),
    ]);
    let tree = with(
        tree,
        &[
            (
                "golden/image.asif",
                info(14 * GB, CloneMark::None, 1, 15 * GB, false),
            ),
            (
                "clones/a/image.asif",
                info(12 * GB, CloneMark::None, 2, 14 * GB, false),
            ),
            (
                "clones/b/image.asif",
                info(9 * GB, CloneMark::None, 3, 12 * GB, false),
            ),
            // Shares with something outside the scan: no partner here.
            (
                "other/notes.img",
                info(GB, CloneMark::None, 4, 2 * GB, false),
            ),
        ],
    );
    assert_eq!(tree.overlap(), ((12 + 9) * GB, true));
    assert_eq!(tree.overlap_below(id(&tree, "clones")), 0);
}

#[test]
fn overlap_never_exceeds_the_shared_bytes() {
    // Exact clones that report less shared space than their size.
    let tree = tree_of(&[("a/x", 10 * MB), ("b/x", 10 * MB), ("c/x", 10 * MB)]);
    let all = info(MB, CloneMark::None, 5, 10 * MB, true);
    let tree = with(tree, &[("a/x", all), ("b/x", all), ("c/x", all)]);
    let (overlap, _) = tree.overlap();
    assert!(overlap <= 30 * MB);
    assert_eq!(overlap, 20 * MB);
}

#[test]
fn comparing_counts_clones_once() {
    let before = tree_of(&[("a/golden", 64 * MB)]);
    let after = tree_of(&[("a/golden", 64 * MB), ("b/clone", 64 * MB)]);
    let all = info(64 * MB, CloneMark::None, 7, 64 * MB, true);
    let after = with(after, &[("a/golden", all), ("b/clone", all)]);
    let cmp = after.compare_with(&before);
    assert_eq!(cmp.delta(&after, 0), Some(0));
    // The new folder itself is new.
    assert_eq!(cmp.delta(&after, id(&after, "b")), Some(64 * MB as i64));
}

#[test]
fn clone_information_is_saved_and_loaded() {
    let tree = tree_of(&[
        ("d/golden", 64 * MB),
        ("d/copy", 0),
        ("e/clone", 64 * MB),
        ("e/changed", 64 * MB),
        ("plain", MB),
    ]);
    let g = id(&tree, "d/golden");
    let map: IdMap<CloneInfo> = [
        (g, info(64 * MB, CloneMark::Copies(1), 7, 64 * MB, true)),
        (
            id(&tree, "d/copy"),
            info(0, CloneMark::Of(g), 7, 64 * MB, true),
        ),
        (
            id(&tree, "e/clone"),
            info(64 * MB, CloneMark::None, 7, 64 * MB, true),
        ),
        (
            id(&tree, "e/changed"),
            info(40 * MB, CloneMark::None, 8, 64 * MB, false),
        ),
    ]
    .into_iter()
    .collect();
    let tree = tree.with_clones(map);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clones.2ds");
    store::save(&tree, &file, 0).unwrap();
    let loaded = store::load(&file).unwrap();

    let by_path = |t: &Tree| {
        let mut v: Vec<(String, CloneInfo)> = t
            .clone_entries()
            .iter()
            .map(|(&n, &i)| (rel(t, n), i))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        // Node ids differ between the two trees; compare marks by path.
        v.into_iter()
            .map(|(p, i)| {
                let mark = match i.mark {
                    CloneMark::Of(k) => format!("of {}", rel(t, k)),
                    m => format!("{m:?}"),
                };
                (p, i.shared, i.id, i.len, i.all, mark)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(by_path(&loaded), by_path(&tree));
    assert_eq!(loaded.overlap(), tree.overlap());
    assert_eq!(loaded.shared(0), tree.shared(0));
    assert!(tree.overlap().0 > 0);

    // A version 1 file has no clone information; it still loads.
    let old = dir.path().join("v1.2ds");
    store::tests::save_version(&tree, &old, 1).unwrap();
    let loaded = store::load(&old).unwrap();
    assert!(loaded.clone_entries().is_empty());
    assert_eq!(loaded.overlap(), (0, false));
    assert_eq!(loaded.stats().size, tree.stats().size);

    // A scan without clones writes no clone section.
    let plain = tree_of(&[("x", MB)]);
    let file = dir.path().join("plain.2ds");
    assert!(!store::save(&plain, &file, 0).unwrap().clones);
    assert!(store::load(&file).unwrap().clone_entries().is_empty());
}

fn rel(t: &Tree, id: NodeId) -> String {
    t.path_of(id)
        .strip_prefix("/scan")
        .unwrap()
        .display()
        .to_string()
}

/// Real clones made with `cp -c` on APFS (the temporary folder's volume).
#[cfg(target_os = "macos")]
mod apfs {
    use super::MB;
    use crate::{scan, store, Progress, ScanOptions, Tree};
    use std::fs;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    fn clone(from: &Path, to: &Path) -> bool {
        Command::new("cp")
            .arg("-c")
            .arg(from)
            .arg(to)
            .status()
            .is_ok_and(|s| s.success())
    }

    fn scan_dir(path: &Path, previous: Option<Arc<Tree>>) -> Tree {
        let opts = ScanOptions {
            previous,
            ..Default::default()
        };
        scan(path, &opts, &Progress::new()).unwrap()
    }

    #[test]
    fn real_clones_are_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("same")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        let golden = root.join("same/golden.img");
        let data: Vec<u8> = (0..8 * MB).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(&golden, &data).unwrap();
        let copies = [
            root.join("same/copy1.img"),
            root.join("same/copy2.img"),
            root.join("other/copy3.img"),
            root.join("other/changed.img"),
        ];
        if !copies.iter().all(|c| clone(&golden, c)) {
            eprintln!("cp -c failed, skipped");
            return;
        }
        // Change the first 2 MB of one clone: it keeps sharing the rest.
        let mut f = fs::OpenOptions::new()
            .write(true)
            .open(root.join("other/changed.img"))
            .unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&vec![1u8; 2 * MB as usize]).unwrap();
        f.sync_all().unwrap();
        drop(f);

        let tree = scan_dir(&root, None);
        if tree.clone_entries().is_empty() {
            eprintln!("no clone information here (not APFS?), skipped");
            return;
        }
        let find = |p: &str| tree.find_path(&root.join(p)).unwrap();
        let size = |p: &str| tree.get(find(p)).unwrap().size;
        // Exact copies next to each other count once; the smallest name
        // keeps the size.
        assert_eq!(size("same/golden.img"), 0);
        assert_eq!(size("same/copy2.img"), 0);
        assert!(size("same/copy1.img") >= 8 * MB);
        assert_eq!(size("same"), size("same/copy1.img"));
        let listed = tree.list_children(find("same"), 10);
        assert_eq!(listed[0].clones, 2);
        assert_eq!(listed[1].clone_of.as_deref(), Some("copy1.img"));
        // The changed clone shares about 6 MB.
        let changed = tree.shared(find("other/changed.img"));
        assert!((5 * MB..=6 * MB).contains(&changed), "shared {changed}");
        // Counted once, everything takes about 8 MB + 2 MB.
        let once = tree.counted_once(0);
        assert!(
            (10 * MB..11 * MB).contains(&once),
            "counted once {once}, overlap {:?}, size {}",
            tree.overlap(),
            tree.stats().size
        );
        let live = tree.reclaimable(0);
        assert!(live <= tree.stats().size);

        // Saving, loading and a rescan that reuses the folders keep it.
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("scan.2ds");
        store::save(&tree, &file, 0).unwrap();
        let loaded = store::load(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(loaded.overlap(), tree.overlap());

        // Folders older than the scan are taken over without reading them.
        let old = SystemTime::now() - Duration::from_secs(3600);
        for d in ["", "same", "other"] {
            fs::File::open(root.join(d))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let first = Arc::new(scan_dir(&root, None));
        let progress = Progress::new();
        let opts = ScanOptions {
            previous: Some(first.clone()),
            ..Default::default()
        };
        let again = scan(&root, &opts, &progress).unwrap();
        assert_eq!(progress.reused.load(Ordering::Relaxed), 3);
        assert_eq!(again.overlap(), tree.overlap());
        assert_eq!(again.stats().size, tree.stats().size);
        assert_eq!(again.clone_entries().len(), tree.clone_entries().len());
        assert_eq!(
            again.list_children(again.find_path(&root.join("same")).unwrap(), 10)[1].clone_of,
            listed[1].clone_of
        );
        // The live byte count leaves shared bytes out.
        assert!(progress.bytes.load(Ordering::Relaxed) <= tree.counted_once(0));
    }
}
