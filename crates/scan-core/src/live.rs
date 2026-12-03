//! Keeping an open scan up to date while the app runs.
//!
//! A [`Watcher`] follows the file system's live change stream (FSEvents on
//! macOS) for the scanned folder. A [`Batcher`] collects the folders it
//! reports and tells when they have settled. A refresh then reads only those
//! folders again and patches the open [`Tree`] in place: files and folders
//! that are still there keep their [`NodeId`], new ones are added at the end
//! of the arena (new folders are scanned as a whole and grafted on), and
//! removed ones are marked removed, as [`Tree::remove`] does. Folder sizes,
//! file counts and categories are added up again along the way to the root,
//! so every folder stays the sum of its children; when clone information
//! changed, the blocks of the files that are new or changed are mapped and
//! the fair shares worked out again (see [`crate::sharing`]).
//!
//! A refresh has steps that need the tree and steps that do not, so an app
//! can keep showing the tree while the disk is read:
//!
//! 1. [`Tree::refresh_plan`] (reads the tree): which folders to read.
//! 2. [`read`] (no tree): reads them, and scans new folders.
//! 3. [`Tree::apply_refresh`] (changes the tree): patches it.
//! 4. Only when clone information changed: [`Tree::clone_plan`] (reads),
//!    [`map_clones`] (no tree) and [`Tree::apply_clones`] (changes).
//!
//! [`refresh`] runs all of them in a row.
//!
//! The app's own writes (saving scans, the history sync file, the web view's
//! storage) land in folders given to the [`Batcher`] as passive: they are
//! read along with the next refresh but never start one, so saving a
//! refreshed scan cannot start another refresh.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::history::{
    self, Fallback, HISTORY_DONE, IDS_WRAPPED, KERNEL_DROPPED, MUST_SCAN_SUBDIRS, ROOT_CHANGED,
    USER_DROPPED,
};
use crate::listing::{self, EntryKind};
use crate::scanner::{self, Ctx, DirTmp, Pending, Progress, ScanOptions};
use crate::sharing::{self, Extents, MapPlan, Sharing};
use crate::tree::{dominant, CloneInfo, CloneMark, IdMap, Kind, NodeId, Tree, NO_PARENT};
use crate::CATEGORY_COUNT;

/// One change reported by the file system: a folder, what happened, and the
/// event id (every later change has a higher one).
#[derive(Clone, Debug)]
pub struct LiveEvent {
    pub path: PathBuf,
    pub flags: u32,
    pub id: u64,
}

/// More changed folders than this in one batch: ask for a full check
/// instead (see [`Batcher::lost`]).
const MAX_BATCH: usize = 200_000;

/// Collects changed folders from live events until they settle.
#[derive(Debug)]
pub struct Batcher {
    root: PathBuf,
    passive: Vec<PathBuf>,
    dirty: HashSet<PathBuf>,
    deep: HashSet<PathBuf>,
    /// An event outside the passive folders arrived.
    active: bool,
    first: Option<Instant>,
    last: Option<Instant>,
    event_id: u64,
    /// Every change up to this event id was handed out in a batch.
    handed: u64,
    lost: Option<Fallback>,
}

/// Folders to read again, taken from a [`Batcher`].
#[derive(Clone, Debug, Default)]
pub struct Batch {
    /// Folders whose entries may have changed.
    pub dirty: Vec<PathBuf>,
    /// Folders below which anything may have changed: every folder in them
    /// is checked (read again when its date changed).
    pub deep: Vec<PathBuf>,
    /// Every change up to this event id is in the batch (0: unknown).
    pub event_id: u64,
}

impl Batch {
    /// A batch that checks the whole scan, for when the change stream lost
    /// track (see [`Batcher::lost`]).
    pub fn everything(root: &Path) -> Self {
        Batch {
            dirty: Vec::new(),
            deep: vec![root.to_path_buf()],
            event_id: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.dirty.is_empty() && self.deep.is_empty()
    }
}

impl Batcher {
    /// `passive`: folders whose changes never start a refresh by themselves
    /// (the app's own files).
    pub fn new(root: &Path, passive: Vec<PathBuf>) -> Self {
        Batcher {
            root: root.to_path_buf(),
            passive,
            dirty: HashSet::new(),
            deep: HashSet::new(),
            active: false,
            first: None,
            last: None,
            event_id: 0,
            handed: 0,
            lost: None,
        }
    }

    /// Every change up to event `id` is already in the scan (the event id
    /// the watcher starts at), for [`Batcher::replay_from`].
    pub fn starting_at(mut self, id: u64) -> Self {
        self.handed = id;
        self
    }

    /// Takes in events as the watcher delivers them.
    pub fn add(&mut self, events: &[LiveEvent], now: Instant) {
        for e in events {
            self.event_id = self.event_id.max(e.id);
            if e.flags & (USER_DROPPED | KERNEL_DROPPED) != 0 {
                self.lose(Fallback::Dropped, now);
                continue;
            }
            if e.flags & IDS_WRAPPED != 0 {
                self.lose(Fallback::IdsWrapped, now);
                continue;
            }
            if e.flags & ROOT_CHANGED != 0 {
                self.lose(Fallback::RootChanged, now);
                continue;
            }
            if e.flags & HISTORY_DONE != 0 {
                continue;
            }
            let Some(path) = history::place(&self.root, &e.path) else {
                continue;
            };
            let passive = self.passive.iter().any(|p| path.starts_with(p));
            if e.flags & MUST_SCAN_SUBDIRS != 0 {
                if path == self.root {
                    self.lose(Fallback::Dropped, now);
                    continue;
                }
                self.deep.insert(path);
            } else {
                self.dirty.insert(path);
            }
            if !passive {
                self.touch(now);
            }
        }
        if self.dirty.len() > MAX_BATCH || self.deep.len() > MAX_BATCH / 100 {
            self.lose(Fallback::TooManyChanges, now);
        }
    }

    fn touch(&mut self, now: Instant) {
        self.active = true;
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    /// The stream lost track: what was collected cannot be trusted. It
    /// still waits for the changes to settle (drops come in bursts), then
    /// [`Batcher::take_lost`] says why.
    fn lose(&mut self, why: Fallback, now: Instant) {
        self.lost.get_or_insert(why);
        self.dirty.clear();
        self.deep.clear();
        self.touch(now);
    }

    /// Why the stream lost track since the last call (events were dropped,
    /// the scanned folder moved, ...). The folders that changed since
    /// [`Batcher::replay_from`] can then be read from the stored history
    /// ([`recover`]); when that fails too, the scan needs a full check
    /// ([`Batch::everything`]).
    pub fn take_lost(&mut self) -> Option<Fallback> {
        self.lost.take()
    }

    /// The event id after which changes have not been handed out in a
    /// batch yet: where to replay the history from after a loss.
    pub fn replay_from(&self) -> u64 {
        self.handed
    }

    /// Whether something waits for a refresh.
    pub fn pending(&self) -> bool {
        self.active
    }

    /// How long to wait before the changes have settled: no new event for
    /// `quiet`, or `max_wait` since the first one. None when nothing waits;
    /// zero when a refresh is due.
    pub fn wait(&self, now: Instant, quiet: Duration, max_wait: Duration) -> Option<Duration> {
        if !self.active {
            return None;
        }
        let (first, last) = (self.first?, self.last?);
        let settle = (last + quiet).min(first + max_wait);
        Some(settle.saturating_duration_since(now))
    }

    /// Takes every folder collected so far, passive ones included.
    pub fn take(&mut self) -> Batch {
        self.active = false;
        self.first = None;
        self.last = None;
        self.handed = self.handed.max(self.event_id);
        Batch {
            dirty: self.dirty.drain().collect(),
            deep: self.deep.drain().collect(),
            event_id: self.event_id,
        }
    }

    /// Puts folders back that a refresh could not finish.
    pub fn requeue(&mut self, paths: Vec<PathBuf>, now: Instant) {
        if paths.is_empty() {
            return;
        }
        self.dirty.extend(paths);
        self.active = true;
        self.first.get_or_insert(now);
        self.last = Some(now);
    }
}

/// A folder of the tree to read again.
#[derive(Debug)]
struct PlannedFolder {
    id: NodeId,
    path: PathBuf,
    /// Names of the subfolders the tree has, sorted (new ones get scanned).
    known: Vec<Box<str>>,
    /// Only read it when its date is not this any more (folders below a
    /// deep change); None: always read it.
    check: Option<i64>,
}

/// What a refresh will read (see [`Tree::refresh_plan`]).
#[derive(Debug)]
pub struct RefreshPlan {
    folders: Vec<PlannedFolder>,
    /// Large files below checked folders, measured again: (folder, path,
    /// size, date).
    large: Vec<(NodeId, PathBuf, u64, i64)>,
    scanned_at: i64,
}

impl RefreshPlan {
    /// Folders that will be read or checked.
    pub fn folders(&self) -> usize {
        self.folders.len()
    }
}

/// What reading a folder found.
enum Outcome {
    /// It no longer exists (or is no folder any more).
    Gone,
    /// It could not be read; `cloud`: a folder whose contents are in the
    /// cloud only.
    Unreadable { cloud: bool },
    /// Its files (with clone information), its subfolders, and the new
    /// subfolders scanned as a whole.
    Listed {
        /// The folder's own size, without its entries.
        own: u64,
        dir: Box<DirTmp>,
        subdirs: Vec<(Box<str>, u64, i64)>,
        new_dirs: Vec<DirTmp>,
    },
}

struct FolderRead {
    id: NodeId,
    path: PathBuf,
    outcome: Outcome,
}

/// Folders read from disk for a refresh (see [`read`]).
pub struct RefreshRead {
    folders: Vec<FolderRead>,
    /// Folders that were only checked and did not change.
    unchanged: usize,
}

impl RefreshRead {
    /// Folders read from disk (new subfolders not counted).
    pub fn folders(&self) -> usize {
        self.folders.len()
    }

    /// Folders that were checked and found unchanged (not read).
    pub fn unchanged(&self) -> usize {
        self.unchanged
    }
}

/// What a refresh changed in the tree.
#[derive(Clone, Debug, Default)]
pub struct RefreshReport {
    /// Folders read again.
    pub folders: usize,
    /// Nodes added (new subfolders count every node inside).
    pub added: usize,
    /// Entries removed (a folder counts once).
    pub removed: usize,
    /// Files whose size, date or kind changed.
    pub changed: usize,
    /// Clone information changed: the clones' blocks need mapping again
    /// ([`Tree::clone_plan`]).
    pub clones_changed: bool,
    /// Folders found in a listing but missing from what was read (they
    /// appeared in between): refresh their parent again.
    pub retry: Vec<PathBuf>,
    /// The scanned folder itself is gone.
    pub root_gone: bool,
}

impl RefreshReport {
    /// Whether the tree changed at all.
    pub fn changed_tree(&self) -> bool {
        self.added + self.removed + self.changed > 0 || self.clones_changed
    }

    /// Adds up the reports of two rounds; `retry` is the later round's.
    pub fn merge(&mut self, later: RefreshReport) {
        self.folders += later.folders;
        self.added += later.added;
        self.removed += later.removed;
        self.changed += later.changed;
        self.clones_changed |= later.clones_changed;
        self.root_gone |= later.root_gone;
        self.retry = later.retry;
    }
}

/// A refresh that finds more folders to read (a removed folder whose parent
/// went too, a folder that appeared while reading) reads them right away, at
/// most this many times.
pub const MAX_ROUNDS: usize = 8;

impl Tree {
    /// Works out which folders a refresh reads (see [`read`]): the changed
    /// folders that are in the scan (a changed folder that is not, the
    /// nearest folder above it that is), and every folder below a deep
    /// change, to be checked.
    pub fn refresh_plan(&self, batch: &Batch) -> RefreshPlan {
        let mut planned: IdMap<Option<i64>> = IdMap::default();
        let excluded = self.excluded();
        let inside = |p: &Path| p.starts_with(self.root_path());
        let skip = |p: &Path| !inside(p) || excluded.iter().any(|e| p.starts_with(e));
        for p in &batch.dirty {
            if skip(p) {
                continue;
            }
            planned.insert(self.nearest_folder(p), None);
        }
        let mut large = Vec::new();
        for p in &batch.deep {
            if skip(p) {
                continue;
            }
            let id = self.nearest_folder(p);
            if self.path_of(id) != *p {
                // A new folder: reading the folder above scans it.
                planned.insert(id, None);
                continue;
            }
            planned.insert(id, None);
            self.for_each_descendant(id, |c, n| {
                if n.kind == Kind::Dir {
                    planned.entry(c).or_insert(Some(n.mtime));
                } else if n.kind == Kind::File && n.size >= scanner::REMEASURE_FROM {
                    large.push(c);
                }
            });
        }
        let large = large
            .into_iter()
            .map(|c| {
                let n = &self.nodes[c as usize];
                (n.parent, self.path_of(c), n.size, n.mtime)
            })
            .collect();
        let mut folders: Vec<PlannedFolder> = planned
            .into_iter()
            .map(|(id, check)| {
                let mut known: Vec<Box<str>> = self.nodes[id as usize]
                    .children
                    .iter()
                    .map(|&c| &self.nodes[c as usize])
                    .filter(|n| !n.removed && n.kind == Kind::Dir)
                    .map(|n| n.name.clone())
                    .collect();
                known.sort_unstable();
                PlannedFolder {
                    id,
                    path: self.path_of(id),
                    known,
                    check,
                }
            })
            .collect();
        folders.sort_unstable_by_key(|f| f.id);
        RefreshPlan {
            folders,
            large,
            scanned_at: self.scanned_at(),
        }
    }

    /// The folder at `path`, or the nearest folder above it in the scan.
    fn nearest_folder(&self, path: &Path) -> NodeId {
        let Ok(rel) = path.strip_prefix(self.root_path()) else {
            return self.root();
        };
        let mut cur = self.root();
        for part in rel.components() {
            let name = part.as_os_str().to_string_lossy();
            let next = self.nodes[cur as usize]
                .children
                .iter()
                .copied()
                .find(|&c| {
                    let n = &self.nodes[c as usize];
                    !n.removed && *n.name == *name
                });
            match next {
                Some(c) if self.nodes[c as usize].kind == Kind::Dir => cur = c,
                _ => break,
            }
        }
        cur
    }

    /// Patches the tree with what [`read`] found: entries that stayed keep
    /// their id, new ones are added, removed ones are marked removed, and
    /// sizes, counts and categories are added up again up to the root.
    pub fn apply_refresh(&mut self, read: RefreshRead) -> RefreshReport {
        let mut report = RefreshReport {
            folders: read.folders.len(),
            ..Default::default()
        };
        let mut folders = read.folders;
        // Folders above first: a folder removed with its parent is skipped.
        folders.sort_by_key(|f| f.path.components().count());
        // Each folder's own size (without what is inside), for every folder
        // whose totals change: the folders read and all folders above them.
        let mut own: IdMap<u64> = IdMap::default();
        for f in &folders {
            let mut cur = f.id;
            while cur != NO_PARENT && !own.contains_key(&cur) {
                if self.nodes.get(cur as usize).is_none_or(|n| n.removed) {
                    break;
                }
                own.insert(cur, self.own_size(cur));
                cur = self.nodes[cur as usize].parent;
            }
        }
        let read_ids: HashSet<NodeId> = folders.iter().map(|f| f.id).collect();
        let mut patch = Patch::default();
        for f in folders {
            let live = self
                .get(f.id)
                .is_some_and(|n| n.kind == Kind::Dir && self.path_of(f.id) == f.path);
            if !live {
                continue;
            }
            match f.outcome {
                Outcome::Gone if f.id == self.root() => report.root_gone = true,
                Outcome::Gone => {
                    let parent = self.nodes[f.id as usize].parent;
                    self.drop_subtree(f.id, &mut patch);
                    self.nodes[parent as usize].children.retain(|&c| c != f.id);
                    report.removed += 1;
                    // The folder above may be gone too, or have new entries.
                    if !read_ids.contains(&parent) {
                        if let Some(p) = f.path.parent() {
                            report.retry.push(p.to_path_buf());
                        }
                    }
                }
                Outcome::Unreadable { cloud } => {
                    let gone: Vec<NodeId> = self.nodes[f.id as usize]
                        .children
                        .iter()
                        .copied()
                        .filter(|&c| self.nodes[c as usize].kind != Kind::Hidden)
                        .collect();
                    report.removed += gone.len();
                    for &c in &gone {
                        self.drop_subtree(c, &mut patch);
                    }
                    let n = &mut self.nodes[f.id as usize];
                    n.children.retain(|c| !gone.contains(c));
                    n.unreadable = !cloud;
                    n.complete = cloud;
                }
                Outcome::Listed {
                    own: own_size,
                    dir,
                    subdirs,
                    new_dirs,
                } => {
                    if f.id != self.root() {
                        own.insert(f.id, own_size);
                    }
                    self.reconcile(
                        &f.path,
                        f.id,
                        *dir,
                        subdirs,
                        new_dirs,
                        &mut patch,
                        &mut report,
                    );
                }
            }
        }
        report.added += patch.added;
        report.removed += patch.removed_files;
        report.changed += patch.changed;
        report.clones_changed |= patch.clones_changed;

        // Add everything up again, deepest folders first (children always
        // have larger ids than their folder).
        let mut ids: Vec<NodeId> = own.keys().copied().collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        for id in ids {
            if self.nodes[id as usize].removed {
                continue;
            }
            self.add_up(id, own[&id]);
        }
        if report.changed_tree() {
            self.unreadable_dirs = self
                .nodes
                .iter()
                .filter(|n| !n.removed && n.kind == Kind::Dir && n.unreadable)
                .count() as u64;
        }
        if patch.clones_changed {
            let clones = std::mem::take(&mut self.clones);
            self.store_clones(clones);
            if let Some(sharing) = self.sharing.as_mut() {
                // Blocks of changed files are mapped again (see `clone_plan`).
                sharing.forget(&patch.modified);
            }
            self.extents.forget(patch.modified.iter().copied());
            self.overlap = self.compute_overlap();
        }
        report
    }

    /// A folder's own size: its size without its children.
    fn own_size(&self, id: NodeId) -> u64 {
        let n = &self.nodes[id as usize];
        let below: u64 = n
            .children
            .iter()
            .map(|&c| &self.nodes[c as usize])
            .filter(|c| !c.removed)
            .map(|c| c.size)
            .sum();
        n.size.saturating_sub(below)
    }

    /// Sets a folder's size, file count and categories from its children.
    fn add_up(&mut self, id: NodeId, own: u64) {
        let (mut size, mut items) = (own, 0u64);
        let mut cats = [0u64; CATEGORY_COUNT];
        let mut complete = true;
        for &c in &self.nodes[id as usize].children {
            let n = &self.nodes[c as usize];
            size += n.size;
            items += n.items;
            match (&n.cats, n.kind) {
                (Some(cc), _) => {
                    for (dst, src) in cats.iter_mut().zip(cc.iter()) {
                        *dst += *src;
                    }
                    complete &= n.complete;
                }
                (None, Kind::Hidden) => {}
                (None, Kind::Dir) => complete &= n.complete,
                (None, _) => cats[n.category.index()] += n.size,
            }
        }
        let n = &mut self.nodes[id as usize];
        n.size = size;
        n.items = items;
        n.category = dominant(&cats);
        n.cats = Some(Box::new(cats));
        if !n.unreadable {
            n.complete = complete;
        }
        self.sort_children(id);
    }

    /// Marks a node and everything below it removed.
    fn drop_subtree(&mut self, id: NodeId, patch: &mut Patch) {
        let mut stack = vec![id];
        while let Some(c) = stack.pop() {
            let n = &mut self.nodes[c as usize];
            n.removed = true;
            stack.extend_from_slice(&n.children);
            if self.clones.remove(&c).is_some() {
                patch.clones_changed = true;
            }
            self.shared_dirs.remove(&c);
        }
    }

    /// Adds a scanned folder (and everything in it) below `parent`.
    fn graft(&mut self, parent: NodeId, dir: DirTmp, patch: &mut Patch) -> NodeId {
        let start = self.nodes.len();
        let count = dir.nodes;
        self.nodes.reserve(count);
        let clones = scanner::fill(
            dir,
            start as NodeId,
            parent,
            &mut self.nodes.spare_capacity_mut()[..count],
        );
        // SAFETY: `fill` initialized exactly these `count` slots.
        unsafe { self.nodes.set_len(start + count) };
        patch.added += count;
        if !clones.is_empty() {
            patch.clones_changed = true;
            self.clones.extend(clones);
        }
        start as NodeId
    }

    /// Makes a folder's entries match a fresh listing of it.
    #[allow(clippy::too_many_arguments)]
    fn reconcile(
        &mut self,
        path: &Path,
        id: NodeId,
        dir: DirTmp,
        subdirs: Vec<(Box<str>, u64, i64)>,
        new_dirs: Vec<DirTmp>,
        patch: &mut Patch,
        report: &mut RefreshReport,
    ) {
        let mut existing: HashMap<Box<str>, NodeId> = HashMap::new();
        let mut children: Vec<NodeId> = Vec::new();
        let mut old_clones: Vec<(NodeId, CloneInfo)> = Vec::new();
        for &c in &self.nodes[id as usize].children {
            let n = &self.nodes[c as usize];
            if n.removed {
                continue;
            }
            if n.kind == Kind::Hidden {
                children.push(c);
                continue;
            }
            if let Some(info) = self.clones.get(&c) {
                old_clones.push((c, *info));
            }
            existing.insert(n.name.clone(), c);
        }
        let DirTmp {
            files,
            clones,
            mtime,
            ..
        } = dir;
        let mut file_ids: Vec<NodeId> = Vec::with_capacity(files.len());
        for f in files {
            let cid = match existing.remove(&f.name) {
                Some(c) if self.nodes[c as usize].kind != Kind::Dir => {
                    // A hard link counted elsewhere has size 0; while it is
                    // unchanged, keep it that way. (An exact clone counted
                    // with its private bytes has size 0 too: its listing
                    // decides, as its original may have changed.)
                    let clone = self.clones.contains_key(&c);
                    let n = &mut self.nodes[c as usize];
                    let link = n.size == 0 && n.mtime == f.mtime && f.kind == Kind::File;
                    let size = if link && !clone { 0 } else { f.size };
                    if n.size != size || n.mtime != f.mtime || n.kind != f.kind {
                        patch.changed += 1;
                        if n.mtime != f.mtime || n.kind != f.kind {
                            patch.modified.push(c);
                        }
                    }
                    n.size = size;
                    n.mtime = f.mtime;
                    n.kind = f.kind;
                    n.category = f.category;
                    n.items = 1;
                    c
                }
                other => {
                    if let Some(c) = other {
                        self.drop_subtree(c, patch);
                        patch.removed_files += 1;
                    }
                    patch.added += 1;
                    self.push_file(id, f)
                }
            };
            file_ids.push(cid);
        }
        // Clone information of this folder's files, as just listed.
        for (c, _) in &old_clones {
            self.clones.remove(c);
        }
        let mut new_clones: Vec<(NodeId, CloneInfo)> = clones
            .into_iter()
            .map(|(i, mut info)| {
                if let CloneMark::Of(k) = info.mark {
                    info.mark = CloneMark::Of(file_ids[k as usize]);
                }
                (file_ids[i as usize], info)
            })
            .collect();
        new_clones.sort_unstable_by_key(|&(c, _)| c);
        old_clones.sort_unstable_by_key(|&(c, _)| c);
        if new_clones != old_clones {
            patch.clones_changed = true;
        }
        self.clones.extend(new_clones);
        children.extend_from_slice(&file_ids);

        let mut fresh: HashMap<Box<str>, DirTmp> =
            new_dirs.into_iter().map(|d| (d.name.clone(), d)).collect();
        for (name, _size, _mtime) in subdirs {
            match existing.remove(&name) {
                Some(c) if self.nodes[c as usize].kind == Kind::Dir => {
                    children.push(c);
                    continue;
                }
                Some(c) => {
                    self.drop_subtree(c, patch);
                    patch.removed_files += 1;
                }
                None => {}
            }
            match fresh.remove(&name) {
                Some(d) => children.push(self.graft(id, d, patch)),
                None => report.retry.push(path.to_path_buf()),
            }
        }
        for (_, c) in existing {
            self.drop_subtree(c, patch);
            patch.removed_files += 1;
        }
        let n = &mut self.nodes[id as usize];
        n.children = children;
        n.mtime = mtime;
        n.unreadable = false;
    }

    /// Adds a file below `parent`.
    fn push_file(&mut self, parent: NodeId, f: scanner::FileTmp) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(crate::tree::Node {
            name: f.name,
            size: f.size,
            items: 1,
            parent,
            kind: f.kind,
            category: f.category,
            unreadable: false,
            removed: false,
            complete: true,
            mtime: f.mtime,
            children: Vec::new(),
            cats: None,
        });
        id
    }

    /// Records that every change up to `event_id` is in the tree, so the
    /// next scan asks the history only for later ones. Does nothing for a
    /// tree without a history mark.
    pub fn advance_history(&mut self, event_id: u64) {
        if let Some(mark) = self.history.as_mut() {
            if event_id > mark.event_id {
                mark.event_id = event_id;
            }
        }
    }

    /// Plans mapping the clones' blocks again after a refresh changed clone
    /// information (macOS): only files that are new or changed are read.
    /// None when there is nothing to map (other systems, scans without
    /// clone information).
    pub fn clone_plan(&self) -> Option<ClonePlan> {
        if !cfg!(target_os = "macos") || !self.is_clone_aware() {
            return None;
        }
        Some(ClonePlan(sharing::plan(self, Some(&self.extents))))
    }

    /// Takes in what [`map_clones`] found and works out the overlap and the
    /// fair shares again.
    pub fn apply_clones(&mut self, mapped: ClonesMapped) {
        self.extents = mapped.extents;
        self.set_sharing(Some(mapped.sharing));
    }
}

/// Bookkeeping while patching.
#[derive(Default)]
struct Patch {
    added: usize,
    removed_files: usize,
    changed: usize,
    clones_changed: bool,
    /// Files whose contents may have changed (their mapped blocks are stale).
    modified: Vec<NodeId>,
}

/// Mapping the clones' blocks for a refresh (see [`Tree::clone_plan`]).
pub struct ClonePlan(MapPlan);

impl ClonePlan {
    /// Files whose blocks are read from disk.
    pub fn to_map(&self) -> usize {
        self.0.to_map()
    }
}

/// The result of [`map_clones`].
pub struct ClonesMapped {
    sharing: Sharing,
    extents: Extents,
}

/// Maps what a [`ClonePlan`] needs, without the tree. None when cancelled
/// through `progress`, or on other systems.
pub fn map_clones(plan: ClonePlan, progress: &Progress) -> Option<ClonesMapped> {
    sharing::run(plan.0, progress).map(|(sharing, extents)| ClonesMapped { sharing, extents })
}

/// Threads a refresh reads with. Few: it runs in the background.
const READ_THREADS: usize = 4;

/// Reads what a [`RefreshPlan`] asks for, without the tree: checked folders
/// whose date changed and folders with a large file that changed are read
/// too, and new subfolders are scanned as a whole.
pub fn read(plan: RefreshPlan, opts: &ScanOptions, progress: &Progress) -> RefreshRead {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(READ_THREADS)
        .thread_name(|i| format!("refresh-{i}"))
        .build();
    match pool {
        Ok(pool) => pool.install(|| read_all(plan, opts, progress)),
        Err(_) => read_all(plan, opts, progress),
    }
}

fn read_all(plan: RefreshPlan, opts: &ScanOptions, progress: &Progress) -> RefreshRead {
    let ctx = Ctx::plain(opts, progress, READ_THREADS);
    // Large files that changed make their folder be read.
    let forced: HashSet<NodeId> = plan
        .large
        .par_iter()
        .filter(|(_, path, size, mtime)| match listing::stat(path) {
            Ok(now) => now.size != *size || now.mtime != *mtime,
            Err(_) => true,
        })
        .map(|(folder, ..)| *folder)
        .collect();
    let slack = plan.scanned_at.saturating_sub(scanner::MTIME_SLACK_NS);
    let results: Vec<Option<FolderRead>> = plan
        .folders
        .into_par_iter()
        .map(|f| {
            if progress.is_cancelled() {
                return None;
            }
            let now = match listing::stat(&f.path) {
                Ok(now) if now.kind == EntryKind::Dir => now,
                _ => {
                    return Some(FolderRead {
                        id: f.id,
                        path: f.path,
                        outcome: Outcome::Gone,
                    })
                }
            };
            if let Some(then) = f.check {
                // As a rescan does: a folder whose date did not change (and
                // is not too close to the scan) has the same entries.
                if now.mtime == then && then != 0 && then < slack && !forced.contains(&f.id) {
                    return None;
                }
            }
            Some(read_folder(f, now.size, now.mtime, &ctx))
        })
        .collect();
    let total = results.len();
    let folders: Vec<FolderRead> = results.into_iter().flatten().collect();
    RefreshRead {
        unchanged: total - folders.len(),
        folders,
    }
}

fn read_folder(f: PlannedFolder, size: u64, mtime: i64, ctx: &Ctx<'_>) -> FolderRead {
    let job = Pending {
        path: f.path.clone(),
        name: Box::from(""),
        size,
        mtime,
        previous: None,
    };
    let outcome = match scanner::list_folder(&job, ctx) {
        Err(dir) => Outcome::Unreadable {
            cloud: !dir.unreadable,
        },
        Ok((dir, subdirs)) => {
            let mut listed = Vec::with_capacity(subdirs.len());
            let mut new_jobs = Vec::new();
            for s in subdirs {
                listed.push((s.name.clone(), s.size, s.mtime));
                if f.known.binary_search(&s.name).is_err() {
                    new_jobs.push(s);
                }
            }
            let new_dirs = new_jobs
                .into_par_iter()
                .map(|job| scanner::scan_dir(job, ctx))
                .collect();
            Outcome::Listed {
                own: size,
                dir: Box::new(dir),
                subdirs: listed,
                new_dirs,
            }
        }
    };
    FolderRead {
        id: f.id,
        path: f.path,
        outcome,
    }
}

/// After the live stream dropped events (see [`Batcher::take_lost`]): the
/// folders that changed after event `since`, read from the stored history
/// (macOS). Fails when that cannot be trusted either; the scan then needs a
/// full check.
pub fn recover(root: &Path, since: u64) -> Result<Batch, Fallback> {
    if since == 0 {
        return Err(Fallback::NoMark);
    }
    let (dirty, deep, now) = history::folders_since(root, since)?;
    Ok(Batch {
        dirty,
        deep,
        event_id: now,
    })
}

/// Runs a whole refresh at once: plans, reads, patches, maps clones when
/// needed and advances the history mark. For tests and benchmarks; the app
/// runs the steps itself to keep the tree readable while the disk is read.
pub fn refresh(tree: &mut Tree, batch: &Batch, opts: &ScanOptions) -> RefreshReport {
    let progress = Progress::new();
    let mut report = RefreshReport::default();
    let mut next = batch.clone();
    for _ in 0..MAX_ROUNDS {
        let plan = tree.refresh_plan(&next);
        let read = read(plan, opts, &progress);
        let round = tree.apply_refresh(read);
        next.dirty = round.retry.clone();
        next.deep.clear();
        report.merge(round);
        if next.dirty.is_empty() || report.root_gone {
            break;
        }
    }
    if report.clones_changed {
        if let Some(plan) = tree.clone_plan() {
            if let Some(mapped) = map_clones(plan, &progress) {
                tree.apply_clones(mapped);
            }
        }
    }
    if report.retry.is_empty() && !report.root_gone {
        tree.advance_history(batch.event_id);
    }
    report
}

impl Sharing {
    /// Leaves files out of the sets whose blocks they may no longer share.
    pub(crate) fn forget(&mut self, ids: &[NodeId]) {
        if ids.is_empty() {
            return;
        }
        let gone: HashSet<NodeId> = ids.iter().copied().collect();
        for set in &mut self.sets {
            if set.members.iter().any(|m| gone.contains(m)) {
                set.members = set
                    .members
                    .iter()
                    .copied()
                    .filter(|m| !gone.contains(m))
                    .collect();
            }
        }
        self.sets.retain(|s| s.members.len() > 1);
    }
}

/// Watches a folder for changes as they happen (macOS: an FSEvents stream).
/// Stops when dropped.
pub struct Watcher {
    #[cfg(target_os = "macos")]
    /// Stops the stream when dropped.
    _stream: sys::Stream,
}

impl Watcher {
    /// Whether this system can watch folders.
    pub fn supported() -> bool {
        cfg!(target_os = "macos")
    }

    /// Starts watching `root`. With `since` (an event id, such as a scan's
    /// history mark) changes made since then are delivered first. `latency`:
    /// how long the system gathers events before delivering them. `sink`
    /// gets the events on the watcher's own thread.
    pub fn start(
        root: &Path,
        since: Option<u64>,
        latency: Duration,
        sink: impl FnMut(Vec<LiveEvent>) + Send + 'static,
    ) -> Option<Watcher> {
        #[cfg(target_os = "macos")]
        {
            sys::Stream::start(root, since, latency, Box::new(sink)).map(|s| Watcher { _stream: s })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (root, since, latency, sink);
            None
        }
    }

    /// The latest event id of the system (macOS), to start a watcher at.
    pub fn current_event_id() -> Option<u64> {
        #[cfg(target_os = "macos")]
        {
            sys::current_event_id()
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::{c_char, c_void, CStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use objc2_core_foundation::{kCFRunLoopDefaultMode, CFArray, CFRetained, CFRunLoop, CFString};
    use objc2_core_services::{
        kFSEventStreamCreateFlagWatchRoot, ConstFSEventStreamRef, FSEventStreamContext,
        FSEventStreamCreate, FSEventStreamEventFlags, FSEventStreamEventId,
        FSEventStreamInvalidate, FSEventStreamRelease, FSEventStreamStart, FSEventStreamStop,
        FSEventsGetCurrentEventId,
    };

    use super::LiveEvent;

    type Sink = Box<dyn FnMut(Vec<LiveEvent>) + Send>;

    /// `kFSEventStreamEventIdSinceNow`.
    const SINCE_NOW: u64 = u64::MAX;

    pub fn current_event_id() -> Option<u64> {
        // SAFETY: plain C call without arguments.
        let id = unsafe { FSEventsGetCurrentEventId() };
        (id != 0).then_some(id)
    }

    /// The watcher thread's run loop, to stop it from another thread.
    struct LoopRef(CFRetained<CFRunLoop>);
    // SAFETY: CFRunLoopStop may be called from any thread; nothing else is
    // done with the run loop outside its own thread.
    unsafe impl Send for LoopRef {}

    pub struct Stream {
        stop: Arc<AtomicBool>,
        run_loop: Option<LoopRef>,
        thread: Option<JoinHandle<()>>,
    }

    unsafe extern "C-unwind" fn callback(
        _stream: ConstFSEventStreamRef,
        info: *mut c_void,
        count: usize,
        paths: NonNull<c_void>,
        flags: NonNull<FSEventStreamEventFlags>,
        ids: NonNull<FSEventStreamEventId>,
    ) {
        // SAFETY: `info` is the Sink passed in the stream context, alive
        // until the stream is released; without kFSEventStreamCreateFlagUseCFTypes
        // `paths` is an array of `count` C strings, and `flags` and `ids`
        // have `count` entries.
        let sink = unsafe { &mut *(info as *mut Sink) };
        let paths = paths.as_ptr() as *const *const c_char;
        let mut events = Vec::with_capacity(count);
        for i in 0..count {
            let flag = unsafe { *flags.as_ptr().add(i) };
            let id = unsafe { *ids.as_ptr().add(i) };
            let raw = unsafe { *paths.add(i) };
            let path = if raw.is_null() {
                PathBuf::new()
            } else {
                let bytes = unsafe { CStr::from_ptr(raw) }.to_bytes();
                let bytes = if bytes.len() > 1 {
                    bytes.strip_suffix(b"/").unwrap_or(bytes)
                } else {
                    bytes
                };
                PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
            };
            events.push(LiveEvent {
                path,
                flags: flag,
                id,
            });
        }
        sink(events);
    }

    impl Stream {
        pub fn start(
            root: &Path,
            since: Option<u64>,
            latency: Duration,
            sink: Sink,
        ) -> Option<Stream> {
            let root = root.to_str()?.to_string();
            let stop = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel::<Option<LoopRef>>();
            let stopping = stop.clone();
            let thread = std::thread::Builder::new()
                .name("fs-watch".into())
                .spawn(move || {
                    let path = CFString::from_str(&root);
                    let paths = CFArray::from_objects(&[&*path]);
                    let info = Box::into_raw(Box::new(sink));
                    let mut context = FSEventStreamContext {
                        version: 0,
                        info: info as *mut c_void,
                        retain: None,
                        release: None,
                        copyDescription: None,
                    };
                    // SAFETY: the arguments are valid for the call;
                    // `context.info` lives until the stream is released.
                    let stream = unsafe {
                        FSEventStreamCreate(
                            None,
                            Some(callback),
                            &mut context,
                            paths.as_opaque(),
                            since.unwrap_or(SINCE_NOW),
                            latency.as_secs_f64(),
                            kFSEventStreamCreateFlagWatchRoot,
                        )
                    };
                    let run_loop = CFRunLoop::current();
                    // SAFETY: a static provided by CoreFoundation.
                    let mode = unsafe { kCFRunLoopDefaultMode };
                    let (Some(run_loop), Some(mode), false) = (run_loop, mode, stream.is_null())
                    else {
                        if !stream.is_null() {
                            // SAFETY: created above, never started.
                            unsafe { FSEventStreamRelease(stream) };
                        }
                        // SAFETY: no stream uses it.
                        drop(unsafe { Box::from_raw(info) });
                        let _ = tx.send(None);
                        return;
                    };
                    #[allow(deprecated)]
                    // SAFETY: valid stream, run loop and mode.
                    unsafe {
                        objc2_core_services::FSEventStreamScheduleWithRunLoop(
                            stream, &run_loop, mode,
                        )
                    };
                    // SAFETY: the stream is scheduled.
                    let started = unsafe { FSEventStreamStart(stream) };
                    let _ = tx.send(started.then(|| LoopRef(run_loop.clone())));
                    while started && !stopping.load(Ordering::Acquire) {
                        CFRunLoop::run_in_mode(Some(mode), 1.0e9, false);
                    }
                    // SAFETY: the stream was scheduled (and maybe started);
                    // after this the callback no longer runs.
                    unsafe {
                        if started {
                            FSEventStreamStop(stream);
                        }
                        FSEventStreamInvalidate(stream);
                        FSEventStreamRelease(stream);
                        drop(Box::from_raw(info));
                    }
                })
                .ok()?;
            match rx.recv() {
                Ok(Some(run_loop)) => Some(Stream {
                    stop,
                    run_loop: Some(run_loop),
                    thread: Some(thread),
                }),
                _ => {
                    let _ = thread.join();
                    None
                }
            }
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(l) = self.run_loop.take() {
                l.0.stop();
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
