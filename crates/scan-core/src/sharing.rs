//! Exact accounting of the blocks that APFS clones share.
//!
//! macOS says how many bytes of a file are shared, not with which file. For
//! exact clones the clone id tells (see [`crate::tree::CloneInfo`]); a clone
//! that was changed afterwards gets its own id. To count those once, the
//! scanner asks where each such file's blocks are on the disk
//! (`F_LOG2PHYS_EXT`): clones of one file report the same device offsets for
//! the blocks they share. A sweep over all these physical ranges finds, for
//! every piece of disk, the files that use it.
//!
//! Which files are mapped:
//!
//! - every file that shares part of its blocks (a changed clone), whatever
//!   its size: there are few (227 on a disk with 1.7M shared files);
//! - one file of every group of exact clones (same clone id) of at least
//!   [`MAP_EXACT_FROM`]: the others use the same blocks, so the group's
//!   members all get that file's ranges. A golden image that changed clones
//!   came from is such a group.
//!
//! Smaller groups of exact clones (most of them: worktrees, app bundles) are
//! not mapped: opening hundreds of thousands of files took a minute (see
//! docs/benchmarks.md). They are still counted once by clone id; only blocks
//! they share with a changed clone are missed (such a changed clone would be
//! smaller than 1 MiB as well, or a part of a large one).

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::tree::{CloneMark, NodeId, Tree};

/// Groups of exact clones whose files are at least this large are mapped.
pub(crate) const MAP_EXACT_FROM: u64 = 1024 * 1024;

/// Files are mapped by this many threads at most. Asking for extents
/// contends inside the kernel: on a disk with 2.8M extents to map, 4 threads
/// took 3.2 s, 8 threads 5 s and 16 threads 18 s (1 thread: 7.4 s).
#[cfg(target_os = "macos")]
const MAP_THREADS: usize = 4;

/// A file with more extents than this is not mapped; it gets the estimate.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MAX_EXTENTS_PER_FILE: usize = 4_000_000;

/// At most this many physical ranges are held at once (24 bytes each).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MAX_RANGES: usize = 24_000_000;

/// Files that use the same physical blocks, and how many bytes of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedSet {
    /// Sorted node ids of the files.
    pub members: Box<[NodeId]>,
    pub bytes: u64,
}

/// What mapping the clones' blocks found (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sharing {
    /// Every piece of disk used by more than one scanned file, grouped by
    /// the set of files that use it.
    pub sets: Vec<SharedSet>,
    /// Clone ids of the exact clones whose blocks were mapped: their overlap
    /// is in `sets`.
    pub mapped_ids: HashSet<u64>,
    /// Changed clones whose blocks could not be mapped (no permission, too
    /// many extents); they get the estimate.
    pub failed: Vec<NodeId>,
}

impl Sharing {
    /// After an exact clone took over from its removed original.
    pub(crate) fn replace_member(&mut self, old: NodeId, new: NodeId) {
        for set in &mut self.sets {
            if let Some(m) = set.members.iter_mut().find(|m| **m == old) {
                *m = new;
                set.members.sort_unstable();
            }
        }
    }
}

/// Files whose blocks are mapped together: one changed clone, or all exact
/// clones with one clone id (they use the same blocks).
#[derive(Debug)]
pub(crate) struct Unit {
    pub members: Vec<NodeId>,
    /// The file whose blocks are mapped.
    pub file: NodeId,
    /// Logical length of that file.
    pub len: u64,
    /// Clone id of exact clones.
    pub exact: Option<u64>,
}

/// The files to map, in a stable order.
pub(crate) fn units(tree: &Tree) -> Vec<Unit> {
    let mut exact: HashMap<u64, Unit> = HashMap::new();
    let mut out = Vec::new();
    for (&id, info) in tree.clone_entries() {
        let n = tree.raw(id);
        if n.removed || matches!(info.mark, CloneMark::Of(_)) {
            continue;
        }
        if info.all && info.id != 0 {
            let u = exact.entry(info.id).or_insert(Unit {
                members: Vec::new(),
                file: id,
                len: info.len,
                exact: Some(info.id),
            });
            u.members.push(id);
            if n.size > tree.raw(u.file).size {
                u.file = id;
                u.len = info.len;
            }
        } else if info.shared > 0 {
            out.push(Unit {
                members: vec![id],
                file: id,
                len: info.len,
                exact: None,
            });
        }
    }
    out.extend(
        exact
            .into_values()
            .filter(|u| tree.raw(u.file).size >= MAP_EXACT_FROM),
    );
    for u in &mut out {
        u.members.sort_unstable();
    }
    out.sort_unstable_by_key(|u| u.file);
    out
}

/// A physical range `[start, end)` on the device used by a unit.
pub(crate) type Range = (u64, u64, u32);

/// Finds every piece of the device used by units with two or more files in
/// all, and returns per set of units (sorted) how many bytes they share.
/// `members[u]` is the number of files of unit `u`. A unit that uses a block
/// twice counts once.
pub(crate) fn sweep(mut ranges: Vec<Range>, members: &[u32]) -> HashMap<Vec<u32>, u64> {
    let mut out: HashMap<Vec<u32>, u64> = HashMap::new();
    ranges.retain(|r| r.1 > r.0);
    ranges.sort_unstable();
    // Ends of the active ranges (min-heap), and how often each unit is in.
    let mut ends: BinaryHeap<std::cmp::Reverse<(u64, u32)>> = BinaryHeap::new();
    let mut active: Vec<(u32, u32)> = Vec::new();
    let mut files = 0u64;
    let mut key: Vec<u32> = Vec::new();
    let mut next = 0;
    let mut pos = 0u64;
    loop {
        // Ranges that start here.
        while next < ranges.len() && ranges[next].0 == pos {
            let (_, end, u) = ranges[next];
            ends.push(std::cmp::Reverse((end, u)));
            match active.binary_search_by_key(&u, |a| a.0) {
                Ok(i) => active[i].1 += 1,
                Err(i) => {
                    active.insert(i, (u, 1));
                    files += members[u as usize] as u64;
                }
            }
            next += 1;
        }
        let Some(&std::cmp::Reverse((first_end, _))) = ends.peek() else {
            match ranges.get(next) {
                Some(r) => {
                    pos = r.0;
                    continue;
                }
                None => break,
            }
        };
        let boundary = ranges.get(next).map_or(first_end, |r| r.0.min(first_end));
        if files >= 2 && boundary > pos {
            key.clear();
            key.extend(active.iter().map(|a| a.0));
            match out.get_mut(key.as_slice()) {
                Some(b) => *b += boundary - pos,
                None => {
                    out.insert(key.clone(), boundary - pos);
                }
            }
        }
        pos = boundary;
        // Ranges that end here.
        while let Some(&std::cmp::Reverse((end, u))) = ends.peek() {
            if end != pos {
                break;
            }
            ends.pop();
            if let Ok(i) = active.binary_search_by_key(&u, |a| a.0) {
                active[i].1 -= 1;
                if active[i].1 == 0 {
                    active.remove(i);
                    files -= members[u as usize] as u64;
                }
            }
        }
    }
    out
}

/// Turns what [`sweep`] found into sets of files.
pub(crate) fn to_sets(found: HashMap<Vec<u32>, u64>, units: &[Unit]) -> Vec<SharedSet> {
    let mut sets: Vec<SharedSet> = found
        .into_iter()
        .map(|(key, bytes)| {
            let mut members: Vec<NodeId> = key
                .iter()
                .flat_map(|&u| units[u as usize].members.iter().copied())
                .collect();
            members.sort_unstable();
            members.dedup();
            SharedSet {
                members: members.into_boxed_slice(),
                bytes,
            }
        })
        .collect();
    sets.sort_unstable_by(|a, b| a.members.cmp(&b.members));
    sets
}

/// Physical ranges of one mapped file, merged and in file order.
pub(crate) type FileRanges = Arc<[(u64, u64)]>;

/// At most this many ranges are kept between scans (16 bytes each), so a
/// refresh maps only files that are new or changed (see [`Extents`]).
const MAX_CACHED_RANGES: usize = 4_000_000;

/// Where the files mapped by the last mapping have their blocks, with the
/// date and length they had then. Kept in memory only (not saved).
#[derive(Debug, Default)]
pub(crate) struct Extents {
    pub(crate) files: HashMap<NodeId, (i64, u64, FileRanges)>,
}

impl Extents {
    /// Forgets files whose blocks may have changed (or that are gone).
    pub(crate) fn forget(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        for id in ids {
            self.files.remove(&id);
        }
    }
}

/// What a mapping has to do: the units, and for each either its ranges from
/// [`Extents`] or the file to map. Made while the tree can be read, run
/// without it (see [`run`]).
pub(crate) struct MapPlan {
    units: Vec<Unit>,
    known: Vec<Option<FileRanges>>,
    /// Per unit: the file whose ranges stand for it, its date and length,
    /// and its path when it must be mapped.
    files: Vec<(NodeId, i64, u64, Option<PathBuf>)>,
}

impl MapPlan {
    /// Units whose blocks must be read from disk.
    pub(crate) fn to_map(&self) -> usize {
        self.known.iter().filter(|k| k.is_none()).count()
    }
}

/// Plans mapping the clones of `tree`. Files in `cache` whose date and
/// length did not change are not mapped again.
pub(crate) fn plan(tree: &Tree, cache: Option<&Extents>) -> MapPlan {
    let units = units(tree);
    let mut known = Vec::with_capacity(units.len());
    let mut files = Vec::with_capacity(units.len());
    let key = |id: NodeId| {
        let len = tree.clone_info(id).map_or(0, |c| c.len);
        (tree.raw(id).mtime, len)
    };
    for u in &units {
        // Exact clones use the same blocks: any member mapped before will do.
        let hit = cache.and_then(|c| {
            u.members.iter().find_map(|&m| {
                let (mtime, len) = key(m);
                match c.files.get(&m) {
                    Some((t, l, r)) if *t == mtime && *l == len && mtime != 0 => {
                        Some((m, r.clone()))
                    }
                    _ => None,
                }
            })
        });
        match hit {
            Some((m, r)) => {
                let (mtime, len) = key(m);
                files.push((m, mtime, len, None));
                known.push(Some(r));
            }
            None => {
                let (mtime, _) = key(u.file);
                files.push((u.file, mtime, u.len, Some(tree.path_of(u.file))));
                known.push(None);
            }
        }
    }
    MapPlan {
        units,
        known,
        files,
    }
}

/// Maps the blocks of the clones in `tree` (macOS). Returns None when the
/// scan was cancelled meanwhile, or on other systems.
pub(crate) fn measure(
    tree: &Tree,
    progress: &crate::scanner::Progress,
) -> Option<(Sharing, Extents)> {
    run(plan(tree, None), progress)
}

/// Runs a [`MapPlan`]: maps what is not known yet and works out which files
/// share which blocks. Needs no access to the tree. Returns the new cache of
/// ranges too. None when cancelled through `progress`, or on other systems.
#[cfg(target_os = "macos")]
pub(crate) fn run(
    plan: MapPlan,
    progress: &crate::scanner::Progress,
) -> Option<(Sharing, Extents)> {
    use rayon::prelude::*;
    use std::sync::atomic::Ordering;

    let MapPlan {
        units,
        known,
        files,
    } = plan;
    if units.is_empty() {
        return Some((Sharing::default(), Extents::default()));
    }
    // Large files are mapped in pieces, so one huge disk image does not
    // keep a single thread busy while the others wait.
    const PIECE: u64 = 1 << 30;
    let mut jobs: Vec<(u32, u64, u64)> = Vec::new();
    for (i, u) in units.iter().enumerate() {
        if known[i].is_some() {
            continue;
        }
        let len = u.len.max(1);
        let mut start = 0;
        while start < len {
            jobs.push((i as u32, start, (start + PIECE).min(len)));
            start += PIECE;
        }
    }
    let paths: Vec<std::ffi::CString> = files
        .iter()
        .map(|(_, _, _, p)| {
            use std::os::unix::ffi::OsStrExt;
            p.as_ref()
                .and_then(|p| std::ffi::CString::new(p.as_os_str().as_bytes()).ok())
                .unwrap_or_default()
        })
        .collect();
    progress
        .clones_total
        .store(jobs.len() as u64, Ordering::Relaxed);
    progress.clones_done.store(0, Ordering::Relaxed);
    progress.measuring.store(true, Ordering::Relaxed);
    let map_all = || -> Vec<Result<Vec<(u64, u64)>, macos::MapError>> {
        jobs.par_iter()
            .map(|&(u, start, end)| {
                if progress.is_cancelled() {
                    return Err(macos::MapError::Cancelled);
                }
                let r = macos::map_range(&paths[u as usize], start, end);
                progress.clones_done.fetch_add(1, Ordering::Relaxed);
                r
            })
            .collect()
    };
    let mapped = if jobs.is_empty() {
        Vec::new()
    } else {
        match rayon::ThreadPoolBuilder::new()
            .num_threads(MAP_THREADS)
            .thread_name(|i| format!("clones-{i}"))
            .build()
        {
            Ok(pool) => pool.install(map_all),
            Err(_) => map_all(),
        }
    };
    progress.measuring.store(false, Ordering::Relaxed);
    if progress.is_cancelled() {
        return None;
    }
    let mut failed_unit = vec![false; units.len()];
    let mut fresh: Vec<Vec<(u64, u64)>> = vec![Vec::new(); units.len()];
    for (&(u, _, _), r) in jobs.iter().zip(mapped) {
        match r {
            Ok(v) => fresh[u as usize].extend(v),
            Err(_) => failed_unit[u as usize] = true,
        }
    }
    let ranges_of: Vec<FileRanges> = known
        .into_iter()
        .zip(fresh)
        .map(|(k, f)| k.unwrap_or_else(|| f.into()))
        .collect();
    finish(units, files, ranges_of, failed_unit)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn run(
    _plan: MapPlan,
    _progress: &crate::scanner::Progress,
) -> Option<(Sharing, Extents)> {
    None
}

/// Sweeps the ranges of every unit (see [`sweep`]) into a [`Sharing`], and
/// keeps the ranges for next time when there are not too many.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn finish(
    units: Vec<Unit>,
    files: Vec<(NodeId, i64, u64, Option<PathBuf>)>,
    ranges_of: Vec<FileRanges>,
    mut failed_unit: Vec<bool>,
) -> Option<(Sharing, Extents)> {
    let mut total = 0usize;
    for (u, r) in ranges_of.iter().enumerate() {
        let n = r.len();
        if n > MAX_EXTENTS_PER_FILE || total + n > MAX_RANGES {
            failed_unit[u] = true;
        } else if !failed_unit[u] {
            total += n;
        }
    }
    let mut ranges: Vec<Range> = Vec::with_capacity(total);
    for (u, r) in ranges_of.iter().enumerate() {
        if !failed_unit[u] {
            ranges.extend(r.iter().map(|&(s, e)| (s, e, u as u32)));
        }
    }
    let members: Vec<u32> = units.iter().map(|u| u.members.len() as u32).collect();
    let found = sweep(ranges, &members);
    let mut sharing = Sharing {
        sets: to_sets(found, &units),
        ..Default::default()
    };
    for (u, unit) in units.iter().enumerate() {
        match (unit.exact, failed_unit[u]) {
            (Some(id), false) => {
                sharing.mapped_ids.insert(id);
            }
            // Exact clones that could not be mapped still count once by
            // their clone id.
            (Some(_), true) => {}
            (None, true) => sharing.failed.push(unit.file),
            (None, false) => {}
        }
    }
    let mut extents = Extents::default();
    if total <= MAX_CACHED_RANGES {
        for (u, (id, mtime, len, _)) in files.into_iter().enumerate() {
            if !failed_unit[u] {
                extents.files.insert(id, (mtime, len, ranges_of[u].clone()));
            }
        }
    }
    Some((sharing, extents))
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::CStr;

    pub(super) enum MapError {
        Cancelled,
        /// Could not be opened or mapped.
        Failed,
    }

    /// Calls that may fail on one file before it is given up.
    const MAX_ERRORS: u32 = 256;

    /// Physical ranges `[start, end)` on the device of the data in
    /// `[from, to)` of a file, merged where they follow each other. Holes of
    /// sparse files are skipped.
    pub(super) fn map_range(path: &CStr, from: u64, to: u64) -> Result<Vec<(u64, u64)>, MapError> {
        // SAFETY: `path` is a valid C string; the descriptor is closed below.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(MapError::Failed);
        }
        let r = map_fd(fd, from as i64, to as i64);
        // SAFETY: `fd` was opened above and is not used afterwards.
        unsafe { libc::close(fd) };
        r
    }

    fn map_fd(fd: i32, from: i64, to: i64) -> Result<Vec<(u64, u64)>, MapError> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut errors = 0u32;
        let mut off = from;
        while off < to {
            // SAFETY: plain system calls on an open descriptor.
            let data = unsafe { libc::lseek(fd, off, libc::SEEK_DATA) };
            let (data, hole) = if data < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) {
                    break; // No data after `off`.
                }
                // No hole support: take the rest as data.
                (off, to)
            } else {
                let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
                (data, if hole <= data { to } else { hole.min(to) })
            };
            if data >= to {
                break;
            }
            let mut pos = data;
            while pos < hole {
                let mut l = libc::log2phys {
                    l2p_flags: 0,
                    l2p_contigbytes: hole - pos,
                    l2p_devoffset: pos,
                };
                // SAFETY: `l` is a valid log2phys the kernel fills in.
                let rc = unsafe { libc::fcntl(fd, libc::F_LOG2PHYS_EXT, &mut l) };
                let (len, dev) = (l.l2p_contigbytes, l.l2p_devoffset);
                if rc < 0 || len <= 0 || dev < 0 {
                    errors += 1;
                    if errors > MAX_ERRORS {
                        return Err(MapError::Failed);
                    }
                    pos += 4096;
                    continue;
                }
                let len = len.min(hole - pos);
                let (start, end) = (dev as u64, (dev + len) as u64);
                match out.last_mut() {
                    Some(last) if last.1 == start => last.1 = end,
                    _ => {
                        if out.len() >= super::MAX_EXTENTS_PER_FILE {
                            return Err(MapError::Failed);
                        }
                        out.push((start, end));
                    }
                }
                pos += len;
            }
            off = hole;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sets(found: &HashMap<Vec<u32>, u64>) -> Vec<(Vec<u32>, u64)> {
        let mut v: Vec<(Vec<u32>, u64)> = found.iter().map(|(k, &b)| (k.clone(), b)).collect();
        v.sort();
        v
    }

    #[test]
    fn sweep_finds_who_shares_what() {
        // Unit 0: [0, 100); unit 1: [50, 150); unit 2: [60, 70) twice.
        let ranges = vec![(0, 100, 0), (50, 150, 1), (60, 70, 2), (65, 70, 2)];
        let found = sweep(ranges, &[1, 1, 1]);
        assert_eq!(
            sets(&found),
            vec![(vec![0, 1], 40), (vec![0, 1, 2], 10)],
            "a unit using a block twice counts once"
        );
    }

    #[test]
    fn a_unit_of_exact_clones_shares_with_itself() {
        // Three exact clones (one unit) and a changed clone of them.
        let ranges = vec![(0, 100, 0), (0, 40, 1), (500, 560, 1)];
        let found = sweep(ranges, &[3, 1]);
        assert_eq!(sets(&found), vec![(vec![0], 60), (vec![0, 1], 40)]);
    }

    #[test]
    fn adjacent_ranges_do_not_overlap() {
        let ranges = vec![(0, 10, 0), (10, 20, 1), (20, 30, 0)];
        assert!(sweep(ranges, &[1, 1]).is_empty());
    }
}
