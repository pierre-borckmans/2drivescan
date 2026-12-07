//! Tests for APFS clone accounting: shared bytes, exact clones in one
//! folder, the overlap of clones counted more than once, saving and loading.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::category::{Category, CATEGORY_COUNT};
use crate::sharing::{self, Sharing, Unit};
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

/// Files made of blocks of 1 MB, given as ranges of block numbers on the
/// disk (`[start, end)`), with their clone information and the sets of
/// files sharing blocks as a scan that mapped them would find.
struct Mapped {
    tree: Tree,
    /// Blocks of each file, by path.
    blocks: Vec<(String, HashSet<u64>)>,
}

fn mapped(files: &[(&str, &[(u64, u64)])]) -> Mapped {
    let blocks: Vec<(String, HashSet<u64>)> = files
        .iter()
        .map(|(p, ranges)| {
            let set: HashSet<u64> = ranges.iter().flat_map(|&(a, b)| a..b).collect();
            (p.to_string(), set)
        })
        .collect();
    let spec: Vec<(&str, u64)> = blocks
        .iter()
        .map(|(p, b)| (p.as_str(), b.len() as u64 * MB))
        .collect();
    let tree = tree_of(&spec);
    let mut users: HashMap<u64, usize> = HashMap::new();
    for (_, b) in &blocks {
        for &x in b {
            *users.entry(x).or_default() += 1;
        }
    }
    // What macOS reports: how much of each file other files share.
    let mut map: IdMap<CloneInfo> = IdMap::default();
    let mut units = Vec::new();
    let mut ranges = Vec::new();
    for (i, ((path, b), (_, file_ranges))) in blocks.iter().zip(files).enumerate() {
        let node = id(&tree, path);
        let shared = b.iter().filter(|x| users[x] > 1).count() as u64 * MB;
        let size = b.len() as u64 * MB;
        if shared > 0 {
            map.insert(
                node,
                info(
                    shared,
                    CloneMark::None,
                    100 + i as u64,
                    size,
                    shared == size,
                ),
            );
        }
        let unit = units.len() as u32;
        units.push(Unit {
            members: vec![node],
            file: node,
            len: size,
            exact: None,
        });
        ranges.extend(file_ranges.iter().map(|&(a, b)| (a * MB, b * MB, unit)));
    }
    let found = sharing::sweep(ranges, &vec![1; units.len()]);
    let sharing = Sharing {
        sets: sharing::to_sets(found, &units),
        ..Default::default()
    };
    Mapped {
        tree: tree.with_clone_data(map, Some(sharing)),
        blocks,
    }
}

impl Mapped {
    /// Blocks used by the files below `dir` ("" for all), and those of them
    /// no file elsewhere uses, in bytes.
    fn expected(&self, dir: &str, gone: &[&str]) -> (u64, u64) {
        let inside = |p: &str| dir.is_empty() || p.starts_with(&format!("{dir}/"));
        let live = self
            .blocks
            .iter()
            .filter(|(p, _)| !gone.contains(&p.as_str()));
        let (mut below, mut outside) = (HashSet::new(), HashSet::new());
        for (p, b) in live {
            if inside(p) {
                below.extend(b.iter().copied());
            } else {
                outside.extend(b.iter().copied());
            }
        }
        let only = below.difference(&outside).count() as u64;
        (below.len() as u64 * MB, only * MB)
    }

    /// Every folder counts each block once, and frees what only it uses.
    fn check(&self, gone: &[&str]) {
        let t = &self.tree;
        let mut dirs: Vec<String> = vec![String::new()];
        for (p, _) in &self.blocks {
            let mut cur = String::new();
            for part in p.split('/').collect::<Vec<_>>().split_last().unwrap().1 {
                cur = if cur.is_empty() {
                    part.to_string()
                } else {
                    format!("{cur}/{part}")
                };
                if !dirs.contains(&cur) {
                    dirs.push(cur.clone());
                }
            }
        }
        for d in &dirs {
            let Some(node) = t.find_path(&Path::new("/scan").join(d)) else {
                continue;
            };
            let (once, frees) = self.expected(d, gone);
            assert_eq!(t.counted_once(node), once, "counted once of '{d}'");
            // What files share is what macOS said during the scan: after a
            // removal, blocks only the removed file shared count as shared
            // still, so what a folder frees is checked before removals only.
            if gone.is_empty() {
                assert_eq!(t.reclaimable(node), frees, "frees of '{d}'");
            }
        }
        let (total, _) = self.expected("", gone);
        let size = t.stats().size;
        assert_eq!(t.overlap(), (size - total, false));
        // Fair shares: every file takes 1/k of each block k files use.
        let live: Vec<&(String, HashSet<u64>)> = self
            .blocks
            .iter()
            .filter(|(p, _)| !gone.contains(&p.as_str()))
            .collect();
        let mut users: HashMap<u64, u64> = HashMap::new();
        for (_, b) in &live {
            for &x in b {
                *users.entry(x).or_default() += 1;
            }
        }
        for (p, b) in &live {
            let want: f64 = b.iter().map(|x| MB as f64 / users[x] as f64).sum();
            let got = t.fair_size(id(t, p)) as f64;
            assert!(
                (got - want).abs() <= 64.0,
                "fair share of '{p}': {got} vs {want}"
            );
        }
        assert_eq!(t.fair_size(0), total, "the root counts every block once");
        check_fair(t);
    }
}

/// Every folder's size is the sum of its children's, in views and lists
/// too, and per category; the root takes every block once.
fn check_fair(t: &Tree) {
    let mut stack = vec![0 as NodeId];
    while let Some(d) = stack.pop() {
        let n = t.get(d).unwrap();
        if n.kind != Kind::Dir {
            continue;
        }
        let kids: u64 = n.children.iter().map(|&c| t.fair_size(c)).sum();
        assert_eq!(t.fair_size(d), kids, "children of '{}' add up", rel(t, d));
        let listed: u64 = t.list_children(d, 1000).iter().map(|v| v.size).sum();
        assert_eq!(listed, kids);
        let cats: u64 = t.fair_category_totals(d).iter().sum();
        assert_eq!(cats, kids, "categories of '{}'", rel(t, d));
        stack.extend_from_slice(&n.children);
    }
    let (overlap, _) = t.overlap();
    assert_eq!(t.fair_size(0), t.stats().size - overlap);
    assert_eq!(t.fair_size(0), t.counted_once(0));
}

#[test]
fn mapped_clone_generations_count_every_block_once() {
    // A golden image regenerated from the previous generation, with VM
    // images cloned from different generations and changed afterwards:
    // older clones keep blocks of older generations.
    //   gen1: 0..100
    //   gen2: gen1 with 0..40 rewritten (200..240)
    //   gen3: gen2 with 40..70 rewritten (300..330)
    let gen1: &[(u64, u64)] = &[(0, 100)];
    let gen2: &[(u64, u64)] = &[(200, 240), (40, 100)];
    let gen3: &[(u64, u64)] = &[(200, 240), (300, 330), (70, 100)];
    let m = mapped(&[
        ("golden/gen-1/image.asif", gen1),
        ("golden/gen-2/image.asif", gen2),
        ("golden/gen-3/image.asif", gen3),
        // Cloned from gen1, then 90..100 rewritten.
        ("vms/a/image.asif", &[(0, 90), (400, 410)]),
        // Cloned from gen2 twice, one changed a little.
        ("vms/b/image.asif", &[(200, 240), (40, 100)]),
        ("vms/c/image.asif", &[(200, 240), (40, 95), (500, 505)]),
        // Cloned from gen3, in another folder.
        (
            "other/d/image.asif",
            &[(200, 240), (300, 330), (70, 100), (600, 620)],
        ),
        ("other/plain.bin", &[(700, 710)]),
    ]);
    m.check(&[]);
    let t = &m.tree;
    // The estimate takes the group to share only its largest shared part.
    assert_ne!(t.estimated_overlap(), t.overlap().0);
    let b = t.fair_size(id(t, "vms/b/image.asif"));
    // Several files together free the blocks only they use.
    let vms: Vec<NodeId> = ["vms/a", "vms/b/image.asif", "vms/c"]
        .iter()
        .map(|p| id(t, p))
        .collect();
    assert_eq!(t.reclaimable_together(&vms), m.expected("vms", &[]).1);
    let golden = id(t, "golden");
    let all3: Vec<NodeId> = ["golden/gen-1", "golden/gen-2", "golden/gen-3"]
        .iter()
        .map(|p| id(t, p))
        .collect();
    assert_eq!(
        t.reclaimable_together(&all3),
        t.reclaimable(golden),
        "the three folders free what their parent frees"
    );
    // An item inside another one is not counted twice.
    let mut with_inner = all3.clone();
    with_inner.push(id(t, "golden/gen-1/image.asif"));
    assert_eq!(t.reclaimable_together(&with_inner), t.reclaimable(golden));
    // Removing files keeps it exact, and the files that shared with them
    // take a larger share.
    let mut m = m;
    let a = id(&m.tree, "vms/a/image.asif");
    let gen1 = id(&m.tree, "golden/gen-1/image.asif");
    let gen1_before = m.tree.fair_size(gen1);
    m.tree.remove(a);
    m.check(&["vms/a/image.asif"]);
    assert!(m.tree.fair_size(gen1) > gen1_before);
    // b shared blocks 40..90 with a as well.
    assert!(m.tree.fair_size(id(&m.tree, "vms/b/image.asif")) > b);
    let gen1 = id(&m.tree, "golden/gen-1");
    m.tree.remove(gen1);
    m.check(&["vms/a/image.asif", "golden/gen-1/image.asif"]);
}

#[test]
fn mapped_sharing_is_saved_and_loaded() {
    let m = mapped(&[
        ("a/x.img", &[(0, 10)]),
        ("b/y.img", &[(0, 6), (20, 24)]),
        ("b/z.img", &[(5, 10), (30, 31)]),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mapped.2ds");
    let summary = store::save(&m.tree, &file, 0).unwrap();
    assert!(summary.sharing);
    // The summary's size counts shared blocks once, as the chart does.
    assert_eq!(summary.size, m.tree.fair_size(m.tree.root()));
    assert_eq!(store::read_summary(&file).unwrap().size, summary.size);
    let loaded = store::load(&file).unwrap();
    assert!(loaded.clones_mapped());
    assert_eq!(loaded.overlap(), m.tree.overlap());
    assert_eq!(loaded.overlap(), (11 * MB, false));
    let b = |t: &Tree| t.overlap_below(id(t, "b"));
    assert_eq!(b(&loaded), b(&m.tree));
    let m = Mapped {
        tree: loaded,
        blocks: m.blocks,
    };
    m.check(&[]);
}

#[test]
fn files_that_could_not_be_mapped_are_estimated() {
    // Two changed clones of a golden image; one could not be opened.
    let tree = tree_of(&[
        ("golden/image.asif", 64 * MB),
        ("vms/a/image.asif", 64 * MB),
        ("vms/b/image.asif", 64 * MB),
    ]);
    let (g, a, b) = (
        id(&tree, "golden/image.asif"),
        id(&tree, "vms/a/image.asif"),
        id(&tree, "vms/b/image.asif"),
    );
    let map: IdMap<CloneInfo> = [
        (g, info(60 * MB, CloneMark::None, 1, 64 * MB, false)),
        (a, info(50 * MB, CloneMark::None, 2, 64 * MB, false)),
        (b, info(40 * MB, CloneMark::None, 3, 64 * MB, false)),
    ]
    .into_iter()
    .collect();
    let sharing = Sharing {
        sets: vec![sharing::SharedSet {
            members: vec![g, a].into_boxed_slice(),
            bytes: 50 * MB,
        }],
        failed: vec![b],
        ..Default::default()
    };
    let tree = tree.with_clone_data(map, Some(sharing));
    // Mapped: 50 MB counted twice; b's 40 MB taken as counted twice too.
    assert_eq!(tree.overlap(), (90 * MB, true));
    assert_eq!(tree.overlap_below(id(&tree, "vms")), 0);
}

#[test]
fn folder_rows_count_clones_once() {
    let m = mapped(&[
        ("users/a/x.img", &[(0, 10)]),
        ("users/b/y.img", &[(0, 10)]),
        ("users/b/z.img", &[(0, 8), (50, 52)]),
        ("tmp/w.img", &[(0, 3)]),
    ]);
    let t = &m.tree;
    m.check(&[]);
    let root = t.view(0, 2, 0.0).unwrap();
    // Counted once: 10 + 2 MB in all.
    assert_eq!(root.size, 12 * MB);
    assert_eq!(root.allocated, Some(33 * MB));
    assert!(root.fair);
    // Blocks 0..3 are used by four files, 3..8 by three, 8..10 by two:
    // tmp/w.img takes a quarter of 3 MB, users the rest.
    let users = &root.children[0];
    assert_eq!(users.name, "users");
    assert_eq!(users.size, 12 * MB - 3 * MB / 4);
    assert_eq!(users.allocated, Some(30 * MB));
    assert_eq!(root.children[1].size, 3 * MB / 4);
    // Rows add up to their folder, largest first.
    let b = t.list_children(id(t, "users/b"), 10);
    assert_eq!(b[0].name, "z.img");
    assert_eq!(b[0].allocated, Some(10 * MB));
    assert!(b[0].fair);
    assert_eq!(
        b.iter().map(|v| v.size).sum::<u64>(),
        t.fair_size(id(t, "users/b"))
    );
    // The folder itself, in its parent's list and in search results.
    let listed = t.list_children(id(t, "users"), 10);
    let row = listed.iter().find(|v| v.name == "b").unwrap();
    assert_eq!(row.size, t.fair_size(id(t, "users/b")));
    assert_eq!(t.search(0, "users", 5)[0].size, users.size);
    let hit = &t.search(0, "z.img", 5)[0];
    assert_eq!((hit.size, hit.allocated), (b[0].size, Some(10 * MB)));
}

#[test]
fn exact_clones_split_their_blocks_evenly() {
    // Small exact clones in three folders (not mapped: below 1 MiB) and a
    // large original with two exact clones next to it and one elsewhere.
    let tree = tree_of(&[
        ("a/x", 300_000),
        ("b/x", 300_000),
        ("c/x", 300_000),
        ("d/golden", 64 * MB),
        ("d/c1", 0),
        ("d/c2", 0),
        ("e/clone", 64 * MB),
        ("e/plain", MB),
    ]);
    let (g, c1, c2, e) = (
        id(&tree, "d/golden"),
        id(&tree, "d/c1"),
        id(&tree, "d/c2"),
        id(&tree, "e/clone"),
    );
    let small = info(300_000, CloneMark::None, 5, 300_000, true);
    let all = |shared, mark| info(shared, mark, 7, 64 * MB, true);
    let map: IdMap<CloneInfo> = [
        (id(&tree, "a/x"), small),
        (id(&tree, "b/x"), small),
        (id(&tree, "c/x"), small),
        (g, all(64 * MB, CloneMark::Copies(2))),
        (c1, all(0, CloneMark::Of(g))),
        (c2, all(0, CloneMark::Of(g))),
        (e, all(64 * MB, CloneMark::None)),
    ]
    .into_iter()
    .collect();
    let mut tree = tree.with_clone_data(map, Some(Sharing::default()));
    for p in ["a/x", "b/x", "c/x"] {
        assert_eq!(tree.fair_size(id(&tree, p)), 100_000);
    }
    // golden, its two clones next to it and the one elsewhere: 16 MB each.
    for f in [g, c1, c2, e] {
        assert_eq!(tree.fair_size(f), 16 * MB);
    }
    assert_eq!(tree.fair_size(id(&tree, "d")), 48 * MB);
    assert_eq!(tree.fair_size(0), 300_000 + 65 * MB);
    check_fair(&tree);
    // Shown with every clone counted in full.
    let d = tree.list_children(id(&tree, "d"), 10);
    assert!(d
        .iter()
        .all(|v| v.size == 16 * MB && v.allocated == Some(64 * MB)));
    // Alone, the original frees nothing; with its clones next to it, it
    // still shares with e/clone; with that too, everything.
    assert_eq!(tree.reclaimable(g), 0);
    assert_eq!(tree.reclaimable_together(&[g, c1, c2]), 0);
    assert_eq!(tree.reclaimable_together(&[g, c1, c2, e]), 64 * MB);
    assert_eq!(
        tree.reclaimable_together(&[id(&tree, "d"), id(&tree, "e")]),
        65 * MB
    );

    // The original goes: its first clone takes over, three files share.
    tree.remove(g);
    check_fair(&tree);
    assert_eq!(tree.fair_size(0), 300_000 + 65 * MB);
    let third = tree.fair_size(e);
    assert!((64 * MB / 3..=64 * MB / 3 + 1).contains(&third));
    // Then the clone elsewhere: the two left in d share everything.
    tree.remove(e);
    check_fair(&tree);
    assert_eq!(tree.fair_size(c1), 32 * MB);
    assert_eq!(tree.fair_size(c2), 32 * MB);
    assert_eq!(tree.fair_size(id(&tree, "d")), 64 * MB);
    // And one of the small clones: the other two take half each.
    tree.remove(id(&tree, "c"));
    assert_eq!(tree.fair_size(id(&tree, "a/x")), 150_000);
    check_fair(&tree);
}

#[test]
fn fair_shares_survive_saving_and_loading() {
    let m = mapped(&[
        ("golden/a.img", &[(0, 10)]),
        ("vms/b.img", &[(0, 6), (20, 24)]),
        ("vms/c.img", &[(5, 10), (30, 31)]),
        ("vms/sub/d.img", &[(0, 3)]),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fair.2ds");
    store::save(&m.tree, &file, 0).unwrap();
    let loaded = store::load(&file).unwrap();
    let sizes = |t: &Tree| {
        let mut v = Vec::new();
        t.for_each_descendant(0, |n, _| v.push((rel(t, n), t.fair_size(n))));
        v.sort();
        v
    };
    // Node ids differ after loading, so a remainder byte of a split may go
    // to another file.
    for (a, b) in sizes(&loaded).iter().zip(sizes(&m.tree)) {
        assert_eq!(a.0, b.0);
        assert!(a.1.abs_diff(b.1) <= 4, "{a:?} vs {b:?}");
    }
    check_fair(&loaded);
}

#[test]
fn fair_shares_of_files_that_could_not_be_mapped_add_up() {
    let tree = tree_of(&[
        ("golden/image.asif", 64 * MB),
        ("vms/a/image.asif", 64 * MB),
        ("vms/b/image.asif", 64 * MB),
    ]);
    let (g, a, b) = (
        id(&tree, "golden/image.asif"),
        id(&tree, "vms/a/image.asif"),
        id(&tree, "vms/b/image.asif"),
    );
    let map: IdMap<CloneInfo> = [
        (g, info(60 * MB, CloneMark::None, 1, 64 * MB, false)),
        (a, info(50 * MB, CloneMark::None, 2, 64 * MB, false)),
        (b, info(40 * MB, CloneMark::None, 3, 64 * MB, false)),
    ]
    .into_iter()
    .collect();
    let sharing = Sharing {
        sets: vec![sharing::SharedSet {
            members: vec![g, a].into_boxed_slice(),
            bytes: 50 * MB,
        }],
        failed: vec![b],
        ..Default::default()
    };
    let tree = tree.with_clone_data(map, Some(sharing));
    // Mapped: g and a split 50 MB. b's shared bytes count elsewhere.
    assert_eq!(tree.fair_size(g), 39 * MB);
    assert_eq!(tree.fair_size(a), 39 * MB);
    assert_eq!(tree.fair_size(b), 24 * MB);
    check_fair(&tree);
}

#[test]
fn scans_without_mapped_blocks_count_clones_once_per_folder() {
    // Older scans: no sharing sets, folder sizes as before.
    let tree = tree_of(&[("a/golden", 64 * MB), ("b/clone", 64 * MB)]);
    let all = info(64 * MB, CloneMark::None, 7, 64 * MB, true);
    let tree = with(tree, &[("a/golden", all), ("b/clone", all)]);
    assert!(!tree.clones_mapped());
    assert_eq!(tree.fair_size(0), 64 * MB);
    assert_eq!(tree.fair_size(id(&tree, "a")), 64 * MB);
    assert!(!tree.view(0, 1, 0.0).unwrap().fair);
    assert_eq!(
        tree.reclaimable_together(&[id(&tree, "a"), id(&tree, "b")]),
        0
    );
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
        // Fair shares: the 6 MB the changed clone still shares are used by
        // five files, the first 2 MB by the four exact clones.
        let near = |got: u64, want: f64| {
            assert!(
                (got as f64 - want * MB as f64).abs() < 64.0 * 1024.0,
                "{got} vs {want} MB"
            )
        };
        for p in [
            "same/golden.img",
            "same/copy1.img",
            "same/copy2.img",
            "other/copy3.img",
        ] {
            near(tree.fair_size(find(p)), 1.7);
        }
        near(tree.fair_size(find("other/changed.img")), 3.2);
        near(tree.fair_size(find("same")), 5.1);
        assert_eq!(tree.fair_size(0), once);
        super::check_fair(&tree);
        // All of them together free everything.
        let all: Vec<_> = ["same", "other"].iter().map(|p| find(p)).collect();
        assert_eq!(tree.reclaimable_together(&all), tree.reclaimable(0));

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

    /// Overwrites `mb` megabytes at megabyte `at` of a file with `byte`.
    fn rewrite(path: &Path, at: u64, mb: u64, byte: u8) {
        let mut f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.seek(SeekFrom::Start(at * MB)).unwrap();
        f.write_all(&vec![byte; (mb * MB) as usize]).unwrap();
        f.sync_all().unwrap();
    }

    #[test]
    fn real_clone_generations_are_counted_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["golden", "gen", "vm"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let p = |name: &str| root.join(name);
        let data: Vec<u8> = (0..8 * MB).map(|i| (i * 13 % 241) as u8 + 1).collect();
        fs::write(p("golden/golden.img"), &data).unwrap();
        fs::File::open(p("golden/golden.img"))
            .unwrap()
            .sync_all()
            .unwrap();
        // golden: G0..G7. gen2: N0 N1 G2..G7. gen3: N0 N1 M2 G3..G7.
        // a: a clone of gen3 with its last MB rewritten. b: a clone of gen2.
        if !clone(&p("golden/golden.img"), &p("gen/gen2.img")) {
            eprintln!("cp -c failed, skipped");
            return;
        }
        rewrite(&p("gen/gen2.img"), 0, 2, 0xA1);
        assert!(clone(&p("gen/gen2.img"), &p("gen/gen3.img")));
        rewrite(&p("gen/gen3.img"), 2, 1, 0xB2);
        assert!(clone(&p("gen/gen3.img"), &p("vm/a.img")));
        rewrite(&p("vm/a.img"), 7, 1, 0xC3);
        assert!(clone(&p("gen/gen2.img"), &p("vm/b.img")));

        let tree = scan_dir(&root, None);
        if tree.clone_entries().is_empty() {
            eprintln!("no clone information here (not APFS?), skipped");
            return;
        }
        assert!(tree.clones_mapped());
        let find = |d: &str| tree.find_path(&root.join(d)).unwrap();
        assert_eq!(tree.stats().size, 40 * MB, "five files of 8 MB");
        assert_eq!(tree.overlap(), (28 * MB, false));
        // G0..G7, N0 N1, M2 and a's last MB.
        assert_eq!(tree.counted_once(0), 12 * MB);
        assert_eq!(tree.counted_once(find("golden")), 8 * MB);
        assert_eq!(tree.counted_once(find("gen")), 9 * MB);
        assert_eq!(tree.counted_once(find("vm")), 10 * MB);
        // The estimate gets this wrong.
        assert_ne!(tree.estimated_overlap(), 28 * MB);
        // Fair shares (blocks used by k files count 1/k for each): golden
        // 2 + 1/3 + 4/5 + 1/4, gen2 and b 1/2 + 1/3 + 4/5 + 1/4, gen3
        // 1/2 + 1/2 + 4/5 + 1/4, a 1/2 + 1/2 + 4/5 + 1.
        let near = |got: u64, want: f64| {
            assert!(
                (got as f64 - want * MB as f64).abs() < 16.0 * 1024.0,
                "{got} vs {want} MB"
            )
        };
        let f = |p: &str| tree.fair_size(find(p));
        near(f("golden"), 2.0 + 1.0 / 3.0 + 0.8 + 0.25);
        near(f("gen/gen2.img"), 0.5 + 1.0 / 3.0 + 0.8 + 0.25);
        near(f("gen/gen3.img"), 0.5 + 0.5 + 0.8 + 0.25);
        near(f("vm/a.img"), 0.5 + 0.5 + 0.8 + 1.0);
        near(f("vm/b.img"), 0.5 + 1.0 / 3.0 + 0.8 + 0.25);
        assert_eq!(tree.fair_size(0), 12 * MB);
        super::check_fair(&tree);
        // Removing the vm folder frees only a's own last MB.
        assert_eq!(tree.reclaimable(find("vm")), MB);

        // Saving and loading keeps it exact.
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("scan.2ds");
        store::save(&tree, &file, 0).unwrap();
        let loaded = store::load(&file).unwrap();
        assert_eq!(loaded.overlap(), tree.overlap());
        assert_eq!(
            loaded.counted_once(loaded.find_path(&root.join("vm")).unwrap()),
            10 * MB
        );
        assert_eq!(loaded.fair_size(0), 12 * MB);
        super::check_fair(&loaded);
    }
}
