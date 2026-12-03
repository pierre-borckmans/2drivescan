//! In-memory representation of a scanned directory hierarchy.
//!
//! Nodes live in a flat arena and refer to each other by [`NodeId`]. IDs stay
//! stable for the lifetime of a [`Tree`], even when nodes are removed, which
//! lets the UI hold on to them across interactions.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::category::{Category, CATEGORY_COUNT};
use crate::history::HistoryMark;
use crate::sharing::{Extents, Sharing};

pub type NodeId = u32;
pub const NO_PARENT: NodeId = u32::MAX;

/// Name of the hidden-space node that holds what could not be attributed to
/// anything more specific (the UI translates it).
pub const HIDDEN_SPACE: &str = "Hidden space";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dir,
    File,
    Link,
    Other,
    /// Synthetic node: used space on a volume that could not be attributed to
    /// any scanned file (snapshots, system files, swap, no permission, ...).
    Hidden,
}

/// How a file relates to exact clones of it in the same folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneMark {
    None,
    /// An exact clone of this sibling (same contents, all blocks shared). It
    /// is counted with the bytes only it uses, so the folder does not count
    /// the same blocks twice.
    Of(NodeId),
    /// Keeps the full size for this many exact clones next to it.
    Copies(u32),
}

/// Clone information of a file (APFS, macOS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloneInfo {
    /// Bytes of the file that other files share (APFS clones). Moving the
    /// file to the Trash does not free them while those files exist.
    pub shared: u64,
    pub mark: CloneMark,
    /// APFS clone id: exact clones of each other have the same one.
    pub id: u64,
    /// Logical length of the file, to guess which changed clones belong
    /// together (see [`Tree::overlap`]).
    pub len: u64,
    /// Every block of the file is shared with another file.
    pub all: bool,
}

/// Hasher for node ids: they are small, distinct integers, so a multiply is
/// enough (and much faster than the default hasher).
#[derive(Default)]
pub(crate) struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.0 = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

pub(crate) type IdMap<V> = HashMap<NodeId, V, BuildHasherDefault<IdHasher>>;

#[derive(Debug)]
pub struct Node {
    pub name: Box<str>,
    /// Allocated size in bytes, including all descendants.
    pub size: u64,
    /// Number of files (non-directories) in this subtree. 1 for a file.
    pub items: u64,
    pub parent: NodeId,
    pub kind: Kind,
    /// For files: their category. For directories: the dominant category.
    pub category: Category,
    /// The directory (or part of it) could not be read.
    pub unreadable: bool,
    pub removed: bool,
    /// Directories: every entry below was read (false for unreadable or
    /// cloud-only folders and for folders an interrupted scan did not finish).
    /// Only complete folders are reused by a later scan.
    pub complete: bool,
    /// Modification time in nanoseconds since the Unix epoch, as seen during
    /// the scan; 0 when unknown. For a folder it changes whenever an entry is
    /// added, removed or renamed, which is what lets a rescan skip unchanged
    /// folders. For files it is shown in lists and used by the age filter.
    pub mtime: i64,
    /// Children sorted by size, largest first.
    pub children: Vec<NodeId>,
    /// Per-category byte totals for directories.
    pub cats: Option<Box<[u64; CATEGORY_COUNT]>>,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }
}

/// Summary information returned to the UI after a scan.
#[derive(Clone, Debug, Serialize)]
pub struct TreeStats {
    pub root_id: NodeId,
    pub root_path: String,
    pub size: u64,
    pub files: u64,
    pub dirs: u64,
    pub unreadable: u64,
    pub hidden: u64,
    /// Bytes of clones counted more than once in `size` (see
    /// [`Tree::overlap`]).
    pub overlap: u64,
    /// `overlap` includes an estimate for changed clones.
    pub overlap_estimated: bool,
    /// False when the scan was interrupted before it finished.
    pub complete: bool,
    /// When the scan started, in milliseconds since the Unix epoch.
    pub scanned_at_ms: i64,
}

/// A node as sent to the UI, optionally with (pruned) children.
#[derive(Clone, Debug, Serialize)]
pub struct ViewNode {
    /// Node id, or -1 for an aggregated group of small items.
    pub id: i64,
    pub name: String,
    /// Size on disk, with blocks that clones share split fairly among them
    /// (see [`Tree::fair_size`]).
    pub size: u64,
    /// Items whose size splits shared blocks (or, in scans that did not map
    /// them, folders whose clones overlap): the size with every clone counted
    /// in full, as if each took its own space.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allocated: Option<u64>,
    /// `size` is a fair share of blocks shared with clones (see
    /// [`Tree::fair_size`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fair: bool,
    pub items: u64,
    pub kind: &'static str,
    pub cat: u8,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
    /// Whether the node has children at all (even if they were pruned).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_children: bool,
    /// A protected folder that cannot be removed (set by the app, which knows
    /// the rules of the operating system).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Bytes shared with other files through APFS clones (see [`CloneInfo`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub shared: u64,
    /// Name of the sibling this file is an exact clone of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone_of: Option<String>,
    /// Number of exact clones of this file in the same folder.
    #[serde(skip_serializing_if = "is_zero")]
    pub clones: u64,
    /// About how much moving it to the Trash frees, when clones make that
    /// differ from its size (see [`Tree::reclaimable`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frees: Option<u64>,
    /// Folders: bytes of clones below it counted more than once in `size`
    /// (see [`Tree::overlap_below`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub overlap: u64,
    /// Change in size since the previous scan (only when comparing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<i64>,
    /// Not present in the previous scan (only when comparing).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new: bool,
    /// Set by the app on nodes that are not files of the scan: the parts of
    /// a disk image that a tool reported (see [`PartInfo`]), and on the disk
    /// image itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<Box<PartInfo>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ViewNode>,
}

/// What the app knows about a node that a tool reported rather than the scan
/// found (kind `"part"`, id -1), or about the disk image that holds such
/// parts. The tree never stores these: the app adds them to views.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PartInfo {
    /// What it is: `"image"` for the disk image itself, otherwise the kind of
    /// part (`"volumes"`, `"volume"`, `"system"`, ...). The UI labels it.
    pub key: &'static str,
    /// The tool the disk image belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<&'static str>,
    /// Disk image: whether a breakdown is shown, and if not, why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    /// Used by a container or machine (or not), when the tool says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_use: Option<bool>,
    /// The size the tool reported, when `size` was scaled down so the parts
    /// fit the disk image's size on disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported: Option<u64>,
    /// Extra facts to show (a container's state, an image's tag, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Command the user can copy (never run by the app).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// A flat search / largest-files hit.
#[derive(Clone, Debug, Serialize)]
pub struct ItemHit {
    pub id: NodeId,
    pub name: String,
    /// As [`ViewNode::size`].
    pub size: u64,
    /// As [`ViewNode::allocated`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allocated: Option<u64>,
    /// As [`ViewNode::fair`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fair: bool,
    pub kind: &'static str,
    pub cat: u8,
    /// Path relative to the node that was searched.
    pub rel_path: String,
    /// Last modified, in milliseconds since the Unix epoch; 0 when unknown.
    pub modified_ms: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub shared: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone_of: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub clones: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frees: Option<u64>,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// Clone fields as sent to the UI.
struct CloneView {
    shared: u64,
    clone_of: Option<String>,
    clones: u64,
    frees: Option<u64>,
}

/// A direct child with its change since the previous scan.
#[derive(Clone, Debug, Serialize)]
pub struct ChangeItem {
    pub id: NodeId,
    pub name: String,
    pub size: u64,
    pub kind: &'static str,
    pub cat: u8,
    pub has_children: bool,
    pub delta: i64,
    pub new: bool,
}

/// Sizes of a tree's nodes in an earlier scan of the same folder, matched by
/// path. Made by [`Tree::compare_with`].
#[derive(Debug, Clone)]
pub struct Comparison {
    /// Indexed by node id of the current tree; [`NOT_BEFORE`] for nodes that
    /// did not exist in the earlier scan.
    previous: Vec<u64>,
    /// When the earlier scan started, in milliseconds since the Unix epoch.
    pub previous_ms: i64,
}

const NOT_BEFORE: u64 = u64::MAX;

impl Comparison {
    /// Size in the earlier scan; None when the node is new (or hidden space).
    pub fn previous(&self, id: NodeId) -> Option<u64> {
        self.previous
            .get(id as usize)
            .copied()
            .filter(|&p| p != NOT_BEFORE)
    }

    /// Change in bytes since the earlier scan. New nodes count fully; hidden
    /// space is left out (it is measured, not scanned).
    pub fn delta(&self, tree: &Tree, id: NodeId) -> Option<i64> {
        let node = tree.get(id)?;
        if node.kind == Kind::Hidden {
            return None;
        }
        // Sizes as shown (shared blocks split fairly), so making a clone
        // inside a folder does not show as growth of that folder.
        let now = tree.fair_size(id).saturating_sub(tree.hidden_below(id)) as i64;
        Some(now - self.previous(id).unwrap_or(0) as i64)
    }

    pub fn is_new(&self, tree: &Tree, id: NodeId) -> bool {
        tree.get(id).is_some_and(|n| n.kind != Kind::Hidden) && self.previous(id).is_none()
    }

    /// Fills in `delta` and `new` on a view (and its children).
    pub fn annotate(&self, tree: &Tree, view: &mut ViewNode) {
        if view.id >= 0 {
            let id = view.id as NodeId;
            view.delta = self.delta(tree, id);
            view.new = self.is_new(tree, id);
        }
        for c in &mut view.children {
            self.annotate(tree, c);
        }
    }

    /// Direct children of `id` that changed, biggest change first.
    pub fn changes(&self, tree: &Tree, id: NodeId, limit: usize) -> Vec<ChangeItem> {
        let Some(node) = tree.get(id) else {
            return Vec::new();
        };
        let mut out: Vec<ChangeItem> = node
            .children
            .iter()
            .filter_map(|&c| {
                let n = tree.get(c)?;
                let delta = self.delta(tree, c)?;
                (delta != 0).then(|| ChangeItem {
                    id: c,
                    name: n.name.to_string(),
                    size: tree.fair_size(c),
                    kind: kind_str(n.kind),
                    cat: n.category as u8,
                    has_children: !n.children.is_empty(),
                    delta,
                    new: self.is_new(tree, c),
                })
            })
            .collect();
        out.sort_by_key(|c| Reverse(c.delta.unsigned_abs()));
        out.truncate(limit);
        out
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Crumb {
    pub id: NodeId,
    pub name: String,
}

pub fn kind_str(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "dir",
        Kind::File => "file",
        Kind::Link => "link",
        Kind::Other => "other",
        Kind::Hidden => "hidden",
    }
}

#[derive(Debug)]
pub struct Tree {
    root_path: PathBuf,
    pub(crate) nodes: Vec<Node>,
    pub(crate) unreadable_dirs: u64,
    pub(crate) hidden: u64,
    /// When the scan started, in nanoseconds since the Unix epoch.
    pub(crate) scanned_at: i64,
    /// The scan ran to the end (it was not cancelled). Unreadable or
    /// cloud-only folders do not make a finished scan unfinished; they only
    /// keep their own folders from being reused (see [`Node::complete`]).
    pub(crate) finished: bool,
    /// Files carry modification times (scans saved before version 0.5 do not).
    file_dates: bool,
    /// Folders the scan was told to skip.
    excluded: Vec<PathBuf>,
    /// Where the file system's change history stood when the scan started.
    pub(crate) history: Option<HistoryMark>,
    /// The scan asked every file whether it shares blocks with clones (macOS).
    /// Folders of a scan that did not are never reused, or their clones
    /// would stay counted at full size.
    clone_aware: bool,
    /// Files that share blocks with other files (APFS clones). Most files do
    /// not, so this is a side map rather than a field of every node.
    pub(crate) clones: IdMap<CloneInfo>,
    /// Shared bytes below each folder that has any (sum of [`CloneInfo::shared`]).
    pub(crate) shared_dirs: IdMap<u64>,
    /// Where clones share blocks, when the scan mapped them (macOS). Without
    /// it, the overlap of changed clones is estimated.
    pub(crate) sharing: Option<Sharing>,
    /// Clone bytes counted more than once in the total, and whether that
    /// includes an estimate.
    pub(crate) overlap: Overlap,
    /// Where the mapped clones have their blocks, so refreshing the scan maps
    /// only files that are new or changed. Not saved.
    pub(crate) extents: Extents,
}

/// Clone bytes counted more than once (see [`Tree::overlap`]).
#[derive(Debug, Default)]
pub(crate) struct Overlap {
    total: u64,
    estimated: bool,
    /// Per folder: the part of `total` among the files below it.
    dirs: IdMap<u64>,
    /// Per folder: shared bytes of clone groups that lie entirely below it
    /// (as far as the scan can tell), so removing the folder frees them.
    contained: IdMap<u64>,
    /// `cuts` holds fair shares: the scan mapped the clones' blocks.
    fair: bool,
    /// Per file that shares blocks: its size minus its fair share (negative
    /// for an exact clone counted with its private bytes only, see
    /// [`CloneMark::Of`]). Per folder with such files below it: the sum of
    /// theirs. See [`Tree::fair_size`].
    cuts: IdMap<i64>,
}

/// Exact clones with one clone id, while adding them up.
struct ExactGroup {
    sum: u64,
    max: u64,
    /// Sum of their [`CloneInfo::shared`].
    shared: u64,
    count: u32,
    len: u64,
    /// The deepest folder holding all of them.
    lca: NodeId,
    /// The largest of them.
    file: NodeId,
}

/// Disjoint sets of pool entries.
struct UnionFind(Vec<usize>);

impl UnionFind {
    fn new(n: usize) -> Self {
        UnionFind((0..n).collect())
    }

    fn find(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }

    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        self.0[a] = b;
    }
}

/// A file (or one copy of exact clones) taking part in the estimate for
/// changed clones.
struct PoolEntry {
    len: u64,
    shared: u64,
    node: NodeId,
    /// A file it stands for (for its name).
    file: NodeId,
    /// Stands for a group of exact clones.
    exact: bool,
    /// Shared bytes that become contained in a folder when this entry joins
    /// a group (exact groups of several copies already are).
    contained: u64,
}

/// Overlap of one group of clones.
struct Part {
    /// The deepest folder holding the group.
    folder: NodeId,
    overlap: u64,
    contained: u64,
    estimated: bool,
}

/// Amounts per folder while working out the exact overlap (see
/// [`Tree::attribute`]).
#[derive(Default)]
struct Attribution {
    overlap: IdMap<u64>,
    /// Per file: size minus fair share (see [`Overlap::cuts`]).
    cuts: IdMap<i64>,
    /// Bytes whose files all lie below the folder.
    inside: IdMap<u64>,
    /// Scratch: folders seen for the current set of files.
    visited: HashSet<NodeId, BuildHasherDefault<IdHasher>>,
}

/// Changed clones smaller than this are not estimated: unrelated files of
/// the same length or name are too common among small files.
const ESTIMATE_FROM: u64 = 1024 * 1024;

impl Tree {
    pub(crate) fn from_nodes(
        root_path: PathBuf,
        nodes: Vec<Node>,
        unreadable_dirs: u64,
        scanned_at: i64,
        finished: bool,
    ) -> Self {
        Tree {
            root_path,
            nodes,
            unreadable_dirs,
            hidden: 0,
            scanned_at,
            finished,
            file_dates: false,
            excluded: Vec::new(),
            history: None,
            clone_aware: false,
            clones: IdMap::default(),
            shared_dirs: IdMap::default(),
            sharing: None,
            overlap: Overlap::default(),
            extents: Extents::default(),
        }
    }

    /// Sets the clone information of files and works out the overlap of
    /// clones, estimating it for changed clones.
    #[cfg(test)]
    pub(crate) fn with_clones(self, clones: IdMap<CloneInfo>) -> Self {
        self.with_clone_data(clones, None)
    }

    /// Sets the clone information of files and where they share blocks.
    pub(crate) fn with_clone_data(
        mut self,
        clones: IdMap<CloneInfo>,
        sharing: Option<Sharing>,
    ) -> Self {
        self.store_clones(clones);
        self.set_sharing(sharing);
        self
    }

    /// Where clones share blocks (see [`Sharing`]) and works out the overlap.
    pub(crate) fn set_sharing(&mut self, sharing: Option<Sharing>) {
        self.sharing = sharing;
        self.overlap = self.compute_overlap();
    }

    pub(crate) fn sharing(&self) -> Option<&Sharing> {
        self.sharing.as_ref()
    }

    /// Maps where the clones of this tree share blocks now, as a scan does
    /// when it finishes (macOS; see [`crate::sharing`]), and works out the
    /// overlap again. Run it on the thread pool that should do the work.
    /// Returns false when nothing was mapped (cancelled through `progress`,
    /// or another system).
    pub fn map_clones(&mut self, progress: &crate::scanner::Progress) -> bool {
        match crate::sharing::measure(self, progress) {
            Some((sharing, extents)) => {
                self.extents = extents;
                self.set_sharing(Some(sharing));
                true
            }
            None => false,
        }
    }

    /// The overlap of clones comes from their mapped blocks (see
    /// [`Tree::overlap`]).
    pub fn clones_mapped(&self) -> bool {
        self.sharing.is_some()
    }

    pub(crate) fn mark_unfinished(&mut self) {
        self.finished = false;
    }

    /// Sets the clone information of files and adds up the shared bytes of
    /// every folder above them. The overlap is left for [`Tree::set_sharing`].
    pub(crate) fn store_clones(&mut self, clones: IdMap<CloneInfo>) {
        let mut per_parent: IdMap<u64> = IdMap::default();
        for (&id, info) in &clones {
            if info.shared > 0 {
                *per_parent
                    .entry(self.nodes[id as usize].parent)
                    .or_default() += info.shared;
            }
        }
        let mut dirs: IdMap<u64> = IdMap::default();
        for (parent, shared) in per_parent {
            let mut cur = parent;
            while cur != NO_PARENT {
                *dirs.entry(cur).or_default() += shared;
                cur = self.nodes[cur as usize].parent;
            }
        }
        self.clones = clones;
        self.shared_dirs = dirs;
    }

    /// Bytes of clones that the scan total counts more than once, and
    /// whether part of it is an estimate. The total minus this is what the
    /// files take on disk.
    ///
    /// Exact clones (all blocks shared, same clone id) are counted once
    /// wherever they are; those in one folder already are, by their folder.
    /// Changed clones get their own clone id and macOS does not say which
    /// file they share with. When the scan mapped where their blocks are
    /// (see [`crate::sharing`]), the overlap is exact: every piece of disk
    /// used by k files counts k - 1 times. Otherwise (scans saved by older
    /// versions, files that could not be opened) it is estimated, see
    /// [`Tree::estimated_overlap`].
    pub fn overlap(&self) -> (u64, bool) {
        (self.overlap.total, self.overlap.estimated)
    }

    /// The part of [`Tree::overlap`] among the files below a folder: for
    /// every piece of disk that k files below the folder use, k - 1 times its
    /// size. A folder's size minus this is what its files take on disk (see
    /// [`Tree::counted_once`]).
    pub fn overlap_below(&self, id: NodeId) -> u64 {
        if self.overlap.total == 0 {
            return 0;
        }
        self.overlap.dirs.get(&id).copied().unwrap_or(0)
    }

    /// What the estimate alone makes of the overlap, without the mapped
    /// blocks: changed clones grouped by length or name, each group taken to
    /// share its largest shared part (for comparisons and benchmarks).
    pub fn estimated_overlap(&self) -> u64 {
        self.estimate_overlap().total
    }

    pub(crate) fn compute_overlap(&self) -> Overlap {
        match &self.sharing {
            Some(sharing) if !self.clones.is_empty() => self.exact_overlap(sharing),
            _ => self.estimate_overlap(),
        }
    }

    /// The overlap from mapped blocks (see [`Tree::overlap`]), and every
    /// file's fair share (see [`Tree::fair_size`]).
    fn exact_overlap(&self, sharing: &Sharing) -> Overlap {
        let mut acc = Attribution::default();
        let copies = self.live_copies();
        let mut users: Vec<NodeId> = Vec::new();
        self.for_each_piece(sharing, &copies, |counted, bytes| {
            self.attribute(counted, bytes, &mut acc);
            split_fairly(counted, bytes, &copies, &mut users, &mut acc.cuts);
        });
        let estimated = self.estimate_failed(sharing, &mut acc);
        let dirs = self.propagate(acc.overlap);
        let mut contained = self.propagate(acc.inside);
        for (&d, &o) in &dirs {
            *contained.entry(d).or_default() += o;
        }
        Overlap {
            total: dirs.get(&0).copied().unwrap_or(0),
            estimated,
            dirs,
            contained,
            fair: true,
            cuts: self.propagate_cuts(acc.cuts),
        }
    }

    /// Exact clones of a file in the same folder ([`CloneMark::Of`]), by
    /// the file they are a clone of (sorted).
    fn live_copies(&self) -> IdMap<Vec<NodeId>> {
        let mut copies: IdMap<Vec<NodeId>> = IdMap::default();
        for (&id, info) in &self.clones {
            if let CloneMark::Of(k) = info.mark {
                if !self.nodes[id as usize].removed && !self.nodes[k as usize].removed {
                    copies.entry(k).or_default().push(id);
                }
            }
        }
        for v in copies.values_mut() {
            v.sort_unstable();
        }
        copies
    }

    /// Calls `f` for every piece of disk that scanned files share, as far as
    /// the mapped blocks and clone ids tell, with the files whose size
    /// counts it (sorted; their exact clones in the same folder, `copies`,
    /// use it too but count only their private bytes) and its length:
    ///
    /// - the sets of files found sharing blocks by mapping them;
    /// - exact clones whose blocks were not mapped, by clone id (all of a
    ///   group's files use the same blocks);
    /// - what is left of a file with exact clones next to it once the
    ///   pieces above are taken out: it shares that with those clones.
    ///
    /// Changed clones that could not be mapped are left out (see
    /// [`Tree::estimate_failed`]).
    fn for_each_piece(
        &self,
        sharing: &Sharing,
        copies: &IdMap<Vec<NodeId>>,
        mut f: impl FnMut(&[NodeId], u64),
    ) {
        let mut pieced: IdMap<u64> = IdMap::default();
        let mut emit = |counted: &[NodeId], bytes: u64| {
            for c in counted {
                if copies.contains_key(c) {
                    *pieced.entry(*c).or_default() += bytes;
                }
            }
            f(counted, bytes);
        };
        let mut live: Vec<NodeId> = Vec::new();
        for set in &sharing.sets {
            live.clear();
            live.extend(
                set.members
                    .iter()
                    .copied()
                    .filter(|&m| !self.nodes[m as usize].removed),
            );
            if !live.is_empty() {
                emit(&live, set.bytes);
            }
        }
        // Exact clones whose blocks were not mapped: by clone id, all of a
        // group's files use the same blocks.
        let mut groups: HashMap<u64, (Vec<NodeId>, u64)> = HashMap::new();
        for (&id, info) in &self.clones {
            let n = &self.nodes[id as usize];
            if n.removed
                || matches!(info.mark, CloneMark::Of(_))
                || !info.all
                || info.id == 0
                || sharing.mapped_ids.contains(&info.id)
            {
                continue;
            }
            let g = groups.entry(info.id).or_insert((Vec::new(), u64::MAX));
            g.0.push(id);
            g.1 = g.1.min(n.size);
        }
        for (mut members, bytes) in groups.into_values() {
            if members.len() > 1 {
                members.sort_unstable();
                emit(&members, bytes);
            }
        }
        let mut keepers: Vec<NodeId> = copies.keys().copied().collect();
        keepers.sort_unstable();
        for k in keepers {
            let rest = self.nodes[k as usize]
                .size
                .saturating_sub(pieced.get(&k).copied().unwrap_or(0));
            f(&[k], rest);
        }
    }

    /// Per-file cuts added up into every folder above them (see
    /// [`Overlap::cuts`]). Folders keep an entry even when theirs adds up to
    /// zero, so their children are known to share.
    fn propagate_cuts(&self, files: IdMap<i64>) -> IdMap<i64> {
        let mut per_parent: IdMap<i64> = IdMap::default();
        for (&f, &c) in &files {
            *per_parent.entry(self.nodes[f as usize].parent).or_default() += c;
        }
        let mut out = files;
        let mut todo: BinaryHeap<NodeId> = per_parent.keys().copied().collect();
        while let Some(id) = todo.pop() {
            let v = per_parent[&id];
            *out.entry(id).or_default() += v;
            let parent = self.nodes[id as usize].parent;
            if parent == NO_PARENT {
                continue;
            }
            debug_assert!(parent < id);
            match per_parent.entry(parent) {
                std::collections::hash_map::Entry::Occupied(mut e) => *e.get_mut() += v,
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                    todo.push(parent);
                }
            }
        }
        out
    }

    /// Adds `bytes` used by all of `files` to the folders above them: a
    /// folder with k of them below it counts the bytes k - 1 times more than
    /// once. Kept as amounts per folder that [`Tree::propagate`] adds up:
    /// walking up from each file, the folder where it meets the files before
    /// it gets the bytes once more (that folder and every one above it hold
    /// one more of them). The deepest folder holding all of them frees the
    /// bytes when removed (`inside`).
    fn attribute(&self, files: &[NodeId], bytes: u64, acc: &mut Attribution) {
        if files.len() < 2 || bytes == 0 {
            return;
        }
        let folder = |id: NodeId| {
            let n = &self.nodes[id as usize];
            if n.kind == Kind::Dir {
                id
            } else {
                n.parent
            }
        };
        let lca = files[1..]
            .iter()
            .fold(folder(files[0]), |l, &f| self.common_folder(l, f));
        acc.visited.clear();
        for (i, &f) in files.iter().enumerate() {
            let mut cur = folder(f);
            while acc.visited.insert(cur) && cur != lca {
                cur = self.nodes[cur as usize].parent;
            }
            if i > 0 {
                *acc.overlap.entry(cur).or_default() += bytes;
            }
        }
        *acc.inside.entry(lca).or_default() += bytes;
    }

    /// Per-folder amounts added up over every folder below: parents always
    /// have smaller ids than their children.
    fn propagate(&self, mut own: IdMap<u64>) -> IdMap<u64> {
        let mut todo: BinaryHeap<NodeId> = own.keys().copied().collect();
        while let Some(id) = todo.pop() {
            let v = own[&id];
            let parent = self.nodes[id as usize].parent;
            if parent == NO_PARENT || v == 0 {
                continue;
            }
            debug_assert!(parent < id);
            match own.entry(parent) {
                std::collections::hash_map::Entry::Occupied(mut e) => *e.get_mut() += v,
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(v);
                    todo.push(parent);
                }
            }
        }
        own.retain(|_, v| *v > 0);
        own
    }

    /// Changed clones whose blocks could not be mapped: estimated by length
    /// or name as in [`Tree::estimate_overlap`]. A group that also holds
    /// mapped files takes all shared bytes of the unmapped ones as counted
    /// twice (the mapped files already count the blocks); otherwise the
    /// largest shared part counts once. Returns whether anything is
    /// estimated.
    fn estimate_failed(&self, sharing: &Sharing, acc: &mut Attribution) -> bool {
        let failed: HashSet<NodeId> = sharing
            .failed
            .iter()
            .copied()
            .filter(|&f| {
                !self.nodes[f as usize].removed && self.clones.get(&f).is_some_and(|c| c.shared > 0)
            })
            .collect();
        if failed.is_empty() {
            return false;
        }
        struct Entry {
            len: u64,
            shared: u64,
            /// The folder holding it (a group of exact clones) or the file.
            node: NodeId,
            /// A file, for its name.
            file: NodeId,
            unmapped: bool,
        }
        let mut pool: Vec<Entry> = Vec::new();
        let mut exact: HashMap<u64, usize> = HashMap::new();
        for (&id, info) in &self.clones {
            let n = &self.nodes[id as usize];
            if n.removed || matches!(info.mark, CloneMark::Of(_)) || info.len < ESTIMATE_FROM {
                continue;
            }
            if info.all && info.id != 0 {
                match exact.get(&info.id) {
                    Some(&i) => {
                        let p = &mut pool[i];
                        p.shared = p.shared.max(n.size);
                        p.node = self.common_folder(p.node, id);
                    }
                    None => {
                        exact.insert(info.id, pool.len());
                        pool.push(Entry {
                            len: info.len,
                            shared: n.size,
                            node: id,
                            file: id,
                            unmapped: false,
                        });
                    }
                }
            } else if info.shared > 0 {
                pool.push(Entry {
                    len: info.len,
                    shared: info.shared,
                    node: id,
                    file: id,
                    unmapped: failed.contains(&id),
                });
            }
        }
        let mut groups = UnionFind::new(pool.len());
        let mut by_len: HashMap<u64, usize> = HashMap::new();
        let mut by_name: HashMap<&str, usize> = HashMap::new();
        for (i, p) in pool.iter().enumerate() {
            match by_len.get(&p.len) {
                Some(&j) => groups.union(i, j),
                None => {
                    by_len.insert(p.len, i);
                }
            }
            let name = &*self.nodes[p.file as usize].name;
            match by_name.get(name) {
                Some(&j) => groups.union(i, j),
                None => {
                    by_name.insert(name, i);
                }
            }
        }
        let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in 0..pool.len() {
            members.entry(groups.find(i)).or_default().push(i);
        }
        for group in members.into_values() {
            let unmapped: Vec<u64> = group
                .iter()
                .map(|&i| &pool[i])
                .filter(|p| p.unmapped)
                .map(|p| p.shared)
                .collect();
            if unmapped.is_empty() || group.len() < 2 {
                continue;
            }
            let sum: u64 = unmapped.iter().sum();
            let overlap = if unmapped.len() < group.len() {
                sum
            } else {
                sum - unmapped.iter().max().copied().unwrap_or(0)
            };
            let lca = group[1..].iter().fold(pool[group[0]].node, |l, &i| {
                self.common_folder(l, pool[i].node)
            });
            *acc.overlap.entry(lca).or_default() += overlap;
            *acc.inside.entry(lca).or_default() += sum - overlap;
            // Fair shares: the files that could not be mapped take the
            // overlap off their sizes, in proportion to what they share.
            let unmapped: Vec<&Entry> = group
                .iter()
                .map(|&i| &pool[i])
                .filter(|p| p.unmapped)
                .collect();
            let mut left = overlap;
            for (i, p) in unmapped.iter().enumerate() {
                let cut = if i + 1 == unmapped.len() {
                    left
                } else {
                    ((overlap as u128 * p.shared as u128) / sum.max(1) as u128) as u64
                };
                let cut = cut.min(left);
                left -= cut;
                *acc.cuts.entry(p.node).or_default() += cut as i64;
            }
        }
        true
    }

    /// The overlap estimated from clone ids, lengths and names (scans that
    /// did not map the blocks of clones).
    fn estimate_overlap(&self) -> Overlap {
        let mut out = Overlap::default();
        if self.clones.is_empty() {
            return out;
        }
        // Exact clones by clone id. Exact clones of a file in the same folder
        // (`Of`) already count only their private bytes, so they are left out.
        let mut exact: HashMap<u64, ExactGroup> = HashMap::new();
        let mut pool: Vec<PoolEntry> = Vec::new();
        let mut shared_total = 0u64;
        for (&id, info) in &self.clones {
            let n = &self.nodes[id as usize];
            if n.removed || matches!(info.mark, CloneMark::Of(_)) {
                continue;
            }
            if info.all && info.id != 0 {
                let g = exact.entry(info.id).or_insert(ExactGroup {
                    sum: 0,
                    max: 0,
                    shared: 0,
                    count: 0,
                    len: info.len,
                    lca: id,
                    file: id,
                });
                g.sum += n.size;
                if n.size > g.max {
                    g.file = id;
                }
                g.max = g.max.max(n.size);
                g.shared += info.shared;
                g.count += 1;
                g.lca = self.common_folder(g.lca, id);
            } else if info.shared > 0 {
                pool.push(PoolEntry {
                    len: info.len,
                    shared: info.shared,
                    node: id,
                    file: id,
                    exact: false,
                    contained: info.shared,
                });
                shared_total += info.shared;
            }
        }
        let mut parts: Vec<Part> = Vec::new();
        for g in exact.into_values() {
            shared_total += g.sum;
            if g.count > 1 {
                parts.push(Part {
                    folder: g.lca,
                    overlap: g.sum - g.max,
                    contained: g.shared,
                    estimated: false,
                });
            }
            // Changed clones of the same file share with one of these copies.
            pool.push(PoolEntry {
                len: g.len,
                shared: g.max,
                node: g.lca,
                file: g.file,
                exact: true,
                contained: if g.count > 1 { 0 } else { g.shared },
            });
        }
        // Changed clones, grouped by length or by name: a clone that was
        // changed keeps its length (an edited document) or its name (a disk
        // image that grew). Small files are left out, as unrelated files of
        // the same length or name are common there.
        pool.retain(|p| p.len >= ESTIMATE_FROM);
        let mut groups = UnionFind::new(pool.len());
        let mut by_len: HashMap<u64, usize> = HashMap::new();
        let mut by_name: HashMap<&str, usize> = HashMap::new();
        for (i, p) in pool.iter().enumerate() {
            if let Some(&j) = by_len.get(&p.len) {
                groups.union(i, j);
            } else {
                by_len.insert(p.len, i);
            }
            let name = &*self.nodes[p.file as usize].name;
            if let Some(&j) = by_name.get(name) {
                groups.union(i, j);
            } else {
                by_name.insert(name, i);
            }
        }
        let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in 0..pool.len() {
            members.entry(groups.find(i)).or_default().push(i);
        }
        for group in members.into_values() {
            let group: Vec<&PoolEntry> = group.iter().map(|&i| &pool[i]).collect();
            if !group.iter().any(|p| !p.exact) {
                continue;
            }
            // All changed clones plus the largest copy of exact clones.
            let biggest_exact = group.iter().filter(|p| p.exact).max_by_key(|p| p.shared);
            let members = group.iter().filter(|p| !p.exact).chain(biggest_exact);
            let (mut sum, mut max, mut contained, mut count) = (0u64, 0u64, 0u64, 0);
            let mut lca = None::<NodeId>;
            for p in members {
                sum += p.shared;
                max = max.max(p.shared);
                contained += p.contained;
                count += 1;
                lca = Some(lca.map_or(p.node, |l| self.common_folder(l, p.node)));
            }
            if count > 1 && sum > max {
                parts.push(Part {
                    folder: lca.unwrap_or(0),
                    overlap: sum - max,
                    contained,
                    estimated: true,
                });
            }
        }
        let raw: u64 = parts.iter().map(|p| p.overlap).sum();
        if raw == 0 {
            return out;
        }
        // Never more than all shared bytes together.
        let total = raw.min(shared_total);
        let scale = |b: u64| ((b as u128 * total as u128) / raw as u128) as u64;
        for part in parts {
            let bytes = scale(part.overlap);
            if bytes == 0 {
                continue;
            }
            out.estimated |= part.estimated;
            let mut cur = part.folder;
            if self.nodes[cur as usize].kind != Kind::Dir {
                cur = self.nodes[cur as usize].parent;
            }
            while cur != NO_PARENT {
                *out.dirs.entry(cur).or_default() += bytes;
                *out.contained.entry(cur).or_default() += part.contained;
                cur = self.nodes[cur as usize].parent;
            }
        }
        out.total = out.dirs.get(&0).copied().unwrap_or(0);
        out
    }

    /// The deepest folder that holds both nodes.
    fn common_folder(&self, a: NodeId, b: NodeId) -> NodeId {
        let depth = |mut n: NodeId| {
            let mut d = 0;
            while self.nodes[n as usize].parent != NO_PARENT {
                n = self.nodes[n as usize].parent;
                d += 1;
            }
            d
        };
        let (mut a, mut b) = (a, b);
        let (mut da, mut db) = (depth(a), depth(b));
        while da > db {
            a = self.nodes[a as usize].parent;
            da -= 1;
        }
        while db > da {
            b = self.nodes[b as usize].parent;
            db -= 1;
        }
        while a != b {
            a = self.nodes[a as usize].parent;
            b = self.nodes[b as usize].parent;
        }
        if self.nodes[a as usize].kind == Kind::Dir {
            a
        } else {
            self.nodes[a as usize].parent
        }
    }

    /// Clone information of every file that has any.
    pub(crate) fn clone_entries(&self) -> &IdMap<CloneInfo> {
        &self.clones
    }

    /// Clone information of a file, if it shares blocks with other files.
    pub fn clone_info(&self, id: NodeId) -> Option<CloneInfo> {
        if self.clones.is_empty() {
            return None;
        }
        self.clones.get(&id).copied()
    }

    /// Bytes of a file or folder that other files share (APFS clones).
    pub fn shared(&self, id: NodeId) -> u64 {
        if self.clones.is_empty() {
            return 0;
        }
        match self.nodes.get(id as usize) {
            Some(n) if n.kind == Kind::Dir => self.shared_dirs.get(&id).copied().unwrap_or(0),
            Some(_) => self.clones.get(&id).map_or(0, |c| c.shared),
            None => 0,
        }
    }

    /// About how many bytes moving this item to the Trash frees: its size
    /// without the blocks it shares with clones elsewhere. A file with exact
    /// clones next to it frees nothing while they stay. For a folder, clones
    /// that are all inside it count once (see [`Tree::overlap_below`]).
    pub fn reclaimable(&self, id: NodeId) -> u64 {
        let Some(n) = self.get(id) else { return 0 };
        if n.kind == Kind::Hidden {
            return 0;
        }
        if let Some(CloneInfo {
            mark: CloneMark::Copies(c),
            ..
        }) = self.clone_info(id)
        {
            if c > 0 {
                return 0;
            }
        }
        if n.kind == Kind::Dir && self.overlap.total > 0 {
            let contained = self.overlap.contained.get(&id).copied().unwrap_or(0);
            return (n.size + contained)
                .saturating_sub(self.shared(id) + self.overlap_below(id))
                .min(n.size);
        }
        n.size.saturating_sub(self.shared(id))
    }

    /// Size counting clones once: the size minus [`Tree::overlap_below`].
    pub fn counted_once(&self, id: NodeId) -> u64 {
        self.get(id)
            .map_or(0, |n| n.size.saturating_sub(self.overlap_below(id)))
    }

    /// The size the app shows. Every piece of disk that k scanned files use
    /// is split equally among them: a file takes its private bytes plus
    /// 1/k of each piece it shares, and a folder the sum of its files. So
    /// children always add up to their folder, and the root to every block
    /// counted once (see [`Tree::overlap`]). Changed clones that could not
    /// be mapped share their estimated overlap in proportion to their shared
    /// bytes. Scans that did not map clones' blocks (saved by older
    /// versions) fall back to [`Tree::counted_once`].
    pub fn fair_size(&self, id: NodeId) -> u64 {
        let Some(n) = self.get(id) else { return 0 };
        if !self.overlap.fair {
            return n.size.saturating_sub(self.overlap_below(id));
        }
        match self.overlap.cuts.get(&id) {
            Some(&cut) => (n.size as i128 - cut as i128).clamp(0, u64::MAX as i128) as u64,
            None => n.size,
        }
    }

    /// Whether [`Tree::fair_size`] of this node splits blocks it shares.
    pub fn is_fair_share(&self, id: NodeId) -> bool {
        self.overlap.fair && self.overlap.cuts.contains_key(&id)
    }

    /// The size with every clone's blocks counted in full, as if each took
    /// its own space: the allocated size, and for an exact clone counted
    /// with its private bytes only ([`CloneMark::Of`]) the size of the file
    /// it is a clone of.
    pub fn full_size(&self, id: NodeId) -> u64 {
        let Some(n) = self.get(id) else { return 0 };
        match self.clone_info(id).map(|c| c.mark) {
            Some(CloneMark::Of(k)) => n.size.max(self.get(k).map_or(0, |k| k.size)),
            _ => n.size,
        }
    }

    /// The node's own size and its size with shared blocks counted in full,
    /// when they differ (for [`ViewNode::allocated`]).
    fn allocated_of(&self, id: NodeId, shown: u64) -> Option<u64> {
        let full = if self.overlap.fair {
            if !self.overlap.cuts.contains_key(&id) {
                return None;
            }
            self.full_size(id)
        } else {
            if self.overlap_below(id) == 0 {
                return None;
            }
            self.nodes[id as usize].size
        };
        (full != shown).then_some(full)
    }

    /// Bytes per category below `id` as [`Tree::fair_size`] counts them.
    pub fn fair_category_totals(&self, id: NodeId) -> [u64; CATEGORY_COUNT] {
        let mut out = self.category_totals(id);
        // Older scans count clones in full here; the overlap is given apart
        // (see `Tree::overlap_below`).
        if !self.is_fair_share(id) {
            return out;
        }
        let n = &self.nodes[id as usize];
        if n.kind != Kind::Dir {
            out = [0; CATEGORY_COUNT];
            out[n.category.index()] = self.fair_size(id);
            return out;
        }
        let mut cut = [0i64; CATEGORY_COUNT];
        let cuts = &self.overlap.cuts;
        if (n.items as usize) < cuts.len() {
            self.for_each_descendant(id, |cid, c| {
                if c.kind != Kind::Dir {
                    if let Some(&v) = cuts.get(&cid) {
                        cut[c.category.index()] += v;
                    }
                }
            });
        } else {
            for (&f, &v) in cuts {
                let c = &self.nodes[f as usize];
                if c.kind != Kind::Dir && !c.removed && self.is_below(f, id) {
                    cut[c.category.index()] += v;
                }
            }
        }
        for (o, c) in out.iter_mut().zip(cut) {
            *o = (*o as i128 - c as i128).clamp(0, u64::MAX as i128) as u64;
        }
        out
    }

    /// Whether `id` lies below folder `dir` (or is it).
    fn is_below(&self, mut id: NodeId, dir: NodeId) -> bool {
        while id != NO_PARENT {
            if id == dir {
                return true;
            }
            id = self.nodes[id as usize].parent;
        }
        false
    }

    /// About how many bytes moving all of `ids` to the Trash together frees:
    /// blocks only they use, so clones that share blocks only with each
    /// other count once. Items inside another item of the list, removed
    /// items and hidden space are left out. Scans that did not map clones'
    /// blocks add up [`Tree::reclaimable`] of each item; blocks of changed
    /// clones that could not be mapped count as staying on the disk.
    pub fn reclaimable_together(&self, ids: &[NodeId]) -> u64 {
        let set: HashSet<NodeId> = ids
            .iter()
            .copied()
            .filter(|&id| self.get(id).is_some_and(|n| n.kind != Kind::Hidden))
            .collect();
        let mut sel: Vec<NodeId> = set
            .iter()
            .copied()
            .filter(|&id| {
                let mut cur = self.nodes[id as usize].parent;
                while cur != NO_PARENT {
                    if set.contains(&cur) {
                        return false;
                    }
                    cur = self.nodes[cur as usize].parent;
                }
                true
            })
            .collect();
        sel.sort_unstable();
        let plain = || sel.iter().map(|&id| self.reclaimable(id)).sum::<u64>();
        let sharing = match &self.sharing {
            Some(s) if sel.len() > 1 && !self.clones.is_empty() => s,
            _ => return plain(),
        };
        // Nothing selected shares blocks: each frees what it frees alone.
        if !sel
            .iter()
            .any(|&id| self.is_fair_share(id) || self.shared(id) > 0)
        {
            return plain();
        }
        let sel_set: HashSet<NodeId> = sel.iter().copied().collect();
        let mut memo: IdMap<bool> = IdMap::default();
        let mut chain: Vec<NodeId> = Vec::new();
        let mut inside = |id: NodeId| -> bool {
            chain.clear();
            let mut cur = id;
            let found = loop {
                if sel_set.contains(&cur) {
                    break true;
                }
                if let Some(&m) = memo.get(&cur) {
                    break m;
                }
                chain.push(cur);
                cur = self.nodes[cur as usize].parent;
                if cur == NO_PARENT {
                    break false;
                }
            };
            for &c in &chain {
                memo.insert(c, found);
            }
            found
        };
        let size: u64 = sel.iter().map(|&id| self.nodes[id as usize].size).sum();
        let copies = self.live_copies();
        // Everything the selected items hold, minus what their files share...
        let mut freed = size as i128;
        for (&f, info) in &self.clones {
            if self.nodes[f as usize].removed || !inside(f) {
                continue;
            }
            freed -= match info.mark {
                CloneMark::Of(_) => 0,
                _ if copies.contains_key(&f) => self.nodes[f as usize].size,
                _ => info.shared,
            } as i128;
        }
        // ...plus each shared piece that only they use, once.
        self.for_each_piece(sharing, &copies, |counted, bytes| {
            let all_in = counted.iter().all(|&c| {
                inside(c)
                    && copies
                        .get(&c)
                        .is_none_or(|cp| cp.iter().all(|&x| inside(x)))
            });
            if all_in {
                freed += bytes as i128;
            }
        });
        freed.clamp(0, size as i128) as u64
    }

    fn clone_view(&self, id: NodeId) -> CloneView {
        let mut v = CloneView {
            shared: self.shared(id),
            clone_of: None,
            clones: 0,
            frees: None,
        };
        match self.clone_info(id).map(|c| c.mark) {
            Some(CloneMark::Of(k)) => v.clone_of = self.get(k).map(|k| k.name.to_string()),
            Some(CloneMark::Copies(c)) => v.clones = c as u64,
            _ => {}
        }
        if v.shared > 0 || v.clones > 0 || self.overlap_below(id) > 0 || self.is_fair_share(id) {
            v.frees = Some(self.reclaimable(id));
        }
        v
    }

    /// Adds `bytes` of shared space to a file and every folder above it.
    fn add_shared(&mut self, id: NodeId, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(c) = self.clones.get_mut(&id) {
            c.shared += bytes;
        }
        let mut cur = self.nodes[id as usize].parent;
        while cur != NO_PARENT {
            *self.shared_dirs.entry(cur).or_default() += bytes;
            cur = self.nodes[cur as usize].parent;
        }
    }

    /// Changes the size of a file and of every folder above it.
    fn grow(&mut self, id: NodeId, delta: i64) {
        let cat = self.nodes[id as usize].category.index();
        let apply = |v: &mut u64| *v = v.saturating_add_signed(delta);
        apply(&mut self.nodes[id as usize].size);
        let mut cur = self.nodes[id as usize].parent;
        while cur != NO_PARENT {
            let n = &mut self.nodes[cur as usize];
            apply(&mut n.size);
            if let Some(c) = n.cats.as_mut() {
                apply(&mut c[cat]);
                n.category = dominant(c);
            }
            cur = n.parent;
        }
    }

    /// Before the original of exact clones is removed: the next clone takes
    /// over its size and shared bytes, since the blocks stay on disk.
    fn promote_clone(&mut self, keeper: NodeId) {
        let Some(CloneInfo {
            shared,
            mark: CloneMark::Copies(_),
            ..
        }) = self.clone_info(keeper)
        else {
            return;
        };
        let parent = self.nodes[keeper as usize].parent;
        let mut copies: Vec<NodeId> = self.nodes[parent as usize]
            .children
            .iter()
            .copied()
            .filter(|&c| {
                c != keeper
                    && !self.nodes[c as usize].removed
                    && self
                        .clones
                        .get(&c)
                        .is_some_and(|i| i.mark == CloneMark::Of(keeper))
            })
            .collect();
        if copies.is_empty() {
            return;
        }
        copies.sort_by(|&a, &b| {
            self.nodes[a as usize]
                .name
                .cmp(&self.nodes[b as usize].name)
        });
        let next = copies[0];
        let delta = self.nodes[keeper as usize].size as i64 - self.nodes[next as usize].size as i64;
        self.grow(next, delta);
        let mark = match copies.len() - 1 {
            0 => CloneMark::None,
            n => CloneMark::Copies(n as u32),
        };
        let info = self.clones[&keeper];
        self.clones.insert(
            next,
            CloneInfo {
                shared: 0,
                mark,
                ..info
            },
        );
        self.add_shared(next, shared);
        // Its blocks are the original's.
        if let Some(sharing) = self.sharing.as_mut() {
            sharing.replace_member(keeper, next);
        }
        for &c in &copies[1..] {
            if let Some(i) = self.clones.get_mut(&c) {
                i.mark = CloneMark::Of(next);
            }
        }
    }

    /// Before an exact clone is removed: its original has one clone less.
    fn forget_clone(&mut self, id: NodeId) {
        let Some(CloneInfo {
            mark: CloneMark::Of(keeper),
            ..
        }) = self.clone_info(id)
        else {
            return;
        };
        if let Some(k) = self.clones.get_mut(&keeper) {
            if let CloneMark::Copies(n) = k.mark {
                k.mark = if n > 1 {
                    CloneMark::Copies(n - 1)
                } else {
                    CloneMark::None
                };
            }
        }
    }

    pub(crate) fn with_meta(mut self, file_dates: bool, excluded: Vec<PathBuf>) -> Self {
        self.file_dates = file_dates;
        self.excluded = excluded;
        self
    }

    pub(crate) fn with_clone_aware(mut self, aware: bool) -> Self {
        self.clone_aware = aware;
        self
    }

    /// Whether the scan looked for APFS clones (see [`CloneInfo`]).
    pub fn is_clone_aware(&self) -> bool {
        self.clone_aware
    }

    pub(crate) fn with_history(mut self, history: Option<HistoryMark>) -> Self {
        self.history = history;
        self
    }

    /// Where the change history stood when the scan started (macOS), so the
    /// next scan can ask what changed since.
    pub fn history(&self) -> Option<&HistoryMark> {
        self.history.as_ref()
    }

    /// Whether files carry modification times.
    pub fn has_file_dates(&self) -> bool {
        self.file_dates
    }

    /// Folders the scan skipped on purpose.
    pub fn excluded(&self) -> &[PathBuf] {
        &self.excluded
    }

    /// False when the scan was interrupted; the tree then holds what was read
    /// so far and can be used to continue later.
    pub fn is_complete(&self) -> bool {
        self.finished && !self.nodes.is_empty()
    }

    /// When the scan started, in nanoseconds since the Unix epoch.
    pub fn scanned_at(&self) -> i64 {
        self.scanned_at
    }

    /// Node by id, including removed ones (for crate-internal walks).
    pub(crate) fn raw(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn root(&self) -> NodeId {
        0
    }

    pub fn root_path(&self) -> &Path {
        &self.root_path
    }

    /// Total number of nodes ever allocated (including removed ones).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id as usize).filter(|n| !n.removed)
    }

    pub fn stats(&self) -> TreeStats {
        let root = &self.nodes[0];
        let dirs = self
            .nodes
            .iter()
            .filter(|n| !n.removed && n.kind == Kind::Dir)
            .count() as u64;
        TreeStats {
            root_id: 0,
            root_path: self.root_path.display().to_string(),
            size: root.size,
            files: root.items,
            dirs,
            unreadable: self.unreadable_dirs,
            hidden: self.hidden,
            overlap: self.overlap.total,
            overlap_estimated: self.overlap.estimated,
            complete: self.is_complete(),
            scanned_at_ms: self.scanned_at / 1_000_000,
        }
    }

    /// Adds synthetic "hidden space" children to the root: used volume space
    /// not accounted for by scanned files. `parts` are known pieces of it,
    /// such as other volumes that share the same disk space; each becomes its
    /// own node (capped so the total stays `bytes`). What is left gets the
    /// name [`HIDDEN_SPACE`]. Does nothing when hidden space was added before.
    pub fn add_hidden_space(&mut self, bytes: u64, parts: &[(String, u64)]) {
        if bytes == 0 || self.hidden > 0 {
            return;
        }
        let mut left = bytes;
        for (name, size) in parts {
            let size = (*size).min(left);
            if size == 0 || name.is_empty() || name == HIDDEN_SPACE {
                continue;
            }
            self.push_hidden(name, size);
            left -= size;
        }
        if left > 0 {
            self.push_hidden(HIDDEN_SPACE, left);
        }
        self.hidden = bytes;
        self.nodes[0].size += bytes;
        self.sort_children(0);
    }

    /// Sets the hidden space to `bytes`, split as [`Tree::add_hidden_space`]
    /// does. Hidden-space nodes that keep their name keep their id; 0 removes
    /// them all. For keeping an open scan up to date.
    pub fn set_hidden_space(&mut self, bytes: u64, parts: &[(String, u64)]) {
        let mut want: Vec<(&str, u64)> = Vec::new();
        let mut left = bytes;
        for (name, size) in parts {
            let size = (*size).min(left);
            if size == 0 || name.is_empty() || name == HIDDEN_SPACE {
                continue;
            }
            want.push((name, size));
            left -= size;
        }
        if left > 0 {
            want.push((HIDDEN_SPACE, left));
        }
        let mut old: HashMap<Box<str>, NodeId> = self.nodes[0]
            .children
            .iter()
            .copied()
            .filter(|&c| self.nodes[c as usize].kind == Kind::Hidden)
            .map(|c| (self.nodes[c as usize].name.clone(), c))
            .collect();
        for (name, size) in want {
            match old.remove(name) {
                Some(id) => self.nodes[id as usize].size = size,
                None => self.push_hidden(name, size),
            }
        }
        for (_, id) in old {
            self.nodes[id as usize].removed = true;
            self.nodes[0].children.retain(|&c| c != id);
        }
        let root = &mut self.nodes[0];
        root.size = root.size.saturating_sub(self.hidden) + bytes;
        self.hidden = bytes;
        self.sort_children(0);
    }

    fn push_hidden(&mut self, name: &str, size: u64) {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(Node {
            name: name.into(),
            size,
            items: 0,
            parent: 0,
            kind: Kind::Hidden,
            category: Category::Other,
            unreadable: false,
            removed: false,
            complete: true,
            mtime: 0,
            children: Vec::new(),
            cats: None,
        });
        self.nodes[0].children.push(id);
    }

    pub(crate) fn sort_children(&mut self, id: NodeId) {
        let mut children = std::mem::take(&mut self.nodes[id as usize].children);
        children.sort_by_key(|&c| Reverse(self.nodes[c as usize].size));
        self.nodes[id as usize].children = children;
    }

    /// Chain of ancestors from the root down to (and including) `id`.
    pub fn ancestors(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut cur = id;
        while cur != NO_PARENT {
            chain.push(cur);
            cur = self.nodes[cur as usize].parent;
        }
        chain.reverse();
        chain
    }

    pub fn crumbs(&self, id: NodeId) -> Vec<Crumb> {
        self.ancestors(id)
            .into_iter()
            .map(|a| Crumb {
                id: a,
                name: self.display_name(a),
            })
            .collect()
    }

    fn display_name(&self, id: NodeId) -> String {
        let node = &self.nodes[id as usize];
        if id == 0 {
            let p = self.root_path.display().to_string();
            return p;
        }
        node.name.to_string()
    }

    /// Absolute file system path of a node.
    pub fn path_of(&self, id: NodeId) -> PathBuf {
        let mut path = self.root_path.clone();
        for a in self.ancestors(id).into_iter().skip(1) {
            path.push(&*self.nodes[a as usize].name);
        }
        path
    }

    fn rel_path(&self, base: NodeId, id: NodeId) -> String {
        let chain = self.ancestors(id);
        let start = chain
            .iter()
            .position(|&a| a == base)
            .map(|p| p + 1)
            .unwrap_or(1);
        let parts: Vec<&str> = chain[start..]
            .iter()
            .map(|&a| &*self.nodes[a as usize].name)
            .collect();
        parts.join(std::path::MAIN_SEPARATOR_STR)
    }

    fn to_view_leaf(&self, id: NodeId) -> ViewNode {
        let n = &self.nodes[id as usize];
        let cv = self.clone_view(id);
        let overlap = self.overlap_below(id);
        let size = self.fair_size(id);
        let allocated = self.allocated_of(id, size);
        ViewNode {
            id: id as i64,
            name: if id == 0 {
                self.display_name(0)
            } else {
                n.name.to_string()
            },
            size,
            allocated,
            fair: self.overlap.fair && allocated.is_some(),
            items: n.items,
            kind: kind_str(n.kind),
            cat: n.category as u8,
            unreadable: n.unreadable,
            has_children: !n.children.is_empty(),
            locked: false,
            shared: cv.shared,
            clone_of: cv.clone_of,
            clones: cv.clones,
            frees: cv.frees,
            overlap,
            delta: None,
            new: false,
            part: None,
            children: Vec::new(),
        }
    }

    /// Builds a pruned subtree for rendering. Children smaller than
    /// `min_fraction` of the view root are merged into one group per parent.
    pub fn view(&self, id: NodeId, depth: u32, min_fraction: f64) -> Option<ViewNode> {
        self.get(id)?;
        let min_size = (self.fair_size(id) as f64 * min_fraction).max(1.0) as u64;
        Some(self.view_rec(id, depth, min_size))
    }

    fn view_rec(&self, id: NodeId, depth: u32, min_size: u64) -> ViewNode {
        let mut v = self.to_view_leaf(id);
        if depth == 0 {
            return v;
        }
        let children = self.children_by_size(id);
        let mut group_size = 0u64;
        let mut group_items = 0u64;
        for (i, &c) in children.iter().enumerate() {
            if self.fair_size(c) < min_size {
                // Children are sorted, so everything after this is smaller.
                for &rest in &children[i..] {
                    group_size += self.fair_size(rest);
                    group_items += 1;
                }
                break;
            }
            v.children.push(self.view_rec(c, depth - 1, min_size));
        }
        if group_items > 0 && group_size > 0 {
            v.children.push(ViewNode {
                id: -1,
                name: String::new(),
                size: group_size,
                allocated: None,
                fair: false,
                items: group_items,
                kind: "group",
                cat: Category::Other as u8,
                unreadable: false,
                has_children: false,
                locked: false,
                shared: 0,
                clone_of: None,
                clones: 0,
                frees: None,
                overlap: 0,
                delta: None,
                new: false,
                part: None,
                children: Vec::new(),
            });
        }
        v
    }

    /// Direct children of `id`, up to `limit` entries; the remainder is
    /// returned as a single group entry.
    pub fn list_children(&self, id: NodeId, limit: usize) -> Vec<ViewNode> {
        if self.get(id).is_none() {
            return Vec::new();
        }
        let children = self.children_by_size(id);
        let mut out: Vec<ViewNode> = children
            .iter()
            .take(limit)
            .map(|&c| self.to_view_leaf(c))
            .collect();
        if children.len() > limit {
            let rest = &children[limit..];
            out.push(ViewNode {
                id: -1,
                name: String::new(),
                size: rest.iter().map(|&c| self.fair_size(c)).sum(),
                allocated: None,
                fair: false,
                items: rest.len() as u64,
                kind: "group",
                cat: Category::Other as u8,
                unreadable: false,
                has_children: false,
                locked: false,
                shared: 0,
                clone_of: None,
                clones: 0,
                frees: None,
                overlap: 0,
                delta: None,
                new: false,
                part: None,
                children: Vec::new(),
            });
        }
        out
    }

    /// Children largest first by the size the UI shows (see
    /// [`Tree::fair_size`]). They are kept sorted by allocated size, which
    /// only differs below folders with files that share blocks.
    fn children_by_size(&self, id: NodeId) -> std::borrow::Cow<'_, [NodeId]> {
        let children = &self.nodes[id as usize].children;
        if !self.is_fair_share(id) && self.overlap_below(id) == 0 {
            return std::borrow::Cow::Borrowed(children);
        }
        let mut sorted = children.clone();
        sorted.sort_by_key(|&c| Reverse(self.fair_size(c)));
        std::borrow::Cow::Owned(sorted)
    }

    /// Iterates all live descendants of `id` (excluding `id` itself), in no
    /// particular order.
    pub fn for_each_descendant(&self, id: NodeId, mut f: impl FnMut(NodeId, &Node)) {
        let mut stack: Vec<NodeId> = self.nodes[id as usize].children.clone();
        while let Some(c) = stack.pop() {
            let n = &self.nodes[c as usize];
            if n.removed {
                continue;
            }
            f(c, n);
            stack.extend_from_slice(&n.children);
        }
    }

    /// The `limit` largest files below `id`.
    pub fn largest_files(&self, id: NodeId, limit: usize) -> Vec<ItemHit> {
        self.largest_files_before(id, limit, None)
    }

    /// The `limit` largest files below `id`, optionally only those last
    /// modified before `before_ns` (nanoseconds since the Unix epoch). Files
    /// with an unknown date are left out by that filter.
    pub fn largest_files_before(
        &self,
        id: NodeId,
        limit: usize,
        before_ns: Option<i64>,
    ) -> Vec<ItemHit> {
        if self.get(id).is_none() || limit == 0 {
            return Vec::new();
        }
        let mut heap: BinaryHeap<Reverse<(u64, NodeId)>> = BinaryHeap::with_capacity(limit + 1);
        self.for_each_descendant(id, |cid, n| {
            let old_enough = before_ns.is_none_or(|b| n.mtime != 0 && n.mtime < b);
            if matches!(n.kind, Kind::File | Kind::Link | Kind::Other) && old_enough {
                let size = self.fair_size(cid);
                if heap.len() < limit {
                    heap.push(Reverse((size, cid)));
                } else if let Some(Reverse((min, _))) = heap.peek() {
                    if size > *min {
                        heap.pop();
                        heap.push(Reverse((size, cid)));
                    }
                }
            }
        });
        let mut hits: Vec<(u64, NodeId)> = heap.into_iter().map(|Reverse(x)| x).collect();
        hits.sort_by_key(|&(size, _)| Reverse(size));
        hits.into_iter().map(|(_, cid)| self.hit(id, cid)).collect()
    }

    fn hit(&self, base: NodeId, id: NodeId) -> ItemHit {
        let n = &self.nodes[id as usize];
        let cv = self.clone_view(id);
        let size = self.fair_size(id);
        let allocated = self.allocated_of(id, size);
        ItemHit {
            id,
            name: n.name.to_string(),
            size,
            allocated,
            fair: self.overlap.fair && allocated.is_some(),
            kind: kind_str(n.kind),
            cat: n.category as u8,
            rel_path: self.rel_path(base, id),
            modified_ms: if n.kind == Kind::Dir {
                0
            } else {
                n.mtime / 1_000_000
            },
            shared: cv.shared,
            clone_of: cv.clone_of,
            clones: cv.clones,
            frees: cv.frees,
        }
    }

    /// The node at an absolute path inside this scan.
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        let rel = path.strip_prefix(&self.root_path).ok()?;
        let mut cur = self.root();
        for part in rel.components() {
            let name = part.as_os_str().to_string_lossy();
            cur = *self.get(cur)?.children.iter().find(|&&c| {
                let n = &self.nodes[c as usize];
                !n.removed && *n.name == *name
            })?;
        }
        self.get(cur).map(|_| cur)
    }

    /// Folders called `name` below `id`; folders inside a match are not
    /// searched (one entry per outermost `node_modules`, say).
    pub fn dirs_named(&self, id: NodeId, name: &str) -> Vec<NodeId> {
        let mut out = Vec::new();
        let Some(node) = self.get(id) else {
            return out;
        };
        let mut stack: Vec<NodeId> = node.children.clone();
        while let Some(c) = stack.pop() {
            let n = &self.nodes[c as usize];
            if n.removed || n.kind != Kind::Dir {
                continue;
            }
            if &*n.name == name {
                out.push(c);
            } else {
                stack.extend_from_slice(&n.children);
            }
        }
        out
    }

    /// Compares this scan with an earlier scan of the same folder.
    pub fn compare_with(&self, earlier: &Tree) -> Comparison {
        let mut previous = vec![NOT_BEFORE; self.nodes.len()];
        if !self.nodes.is_empty() && !earlier.nodes.is_empty() {
            previous[0] = earlier.fair_size(0).saturating_sub(earlier.hidden);
            let mut stack = vec![(0 as NodeId, 0 as NodeId)];
            while let Some((cur, old)) = stack.pop() {
                let old_children = &earlier.nodes[old as usize].children;
                // Small folders: a linear search is cheaper than a map.
                let by_name: Option<std::collections::HashMap<&str, NodeId>> =
                    (old_children.len() > 16).then(|| {
                        old_children
                            .iter()
                            .map(|&c| (&*earlier.nodes[c as usize].name, c))
                            .collect()
                    });
                for &c in &self.nodes[cur as usize].children {
                    let n = &self.nodes[c as usize];
                    if n.kind == Kind::Hidden {
                        continue;
                    }
                    let found = match &by_name {
                        Some(map) => map.get(&*n.name).copied(),
                        None => old_children
                            .iter()
                            .copied()
                            .find(|&o| *earlier.nodes[o as usize].name == *n.name),
                    };
                    let Some(o) = found else { continue };
                    let on = &earlier.nodes[o as usize];
                    if on.removed || (on.kind == Kind::Dir) != (n.kind == Kind::Dir) {
                        continue;
                    }
                    previous[c as usize] = earlier.fair_size(o);
                    if n.kind == Kind::Dir {
                        stack.push((c, o));
                    }
                }
            }
        }
        Comparison {
            previous,
            previous_ms: earlier.scanned_at / 1_000_000,
        }
    }

    /// Case-insensitive substring search on names below `id`, largest first.
    pub fn search(&self, id: NodeId, query: &str, limit: usize) -> Vec<ItemHit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || self.get(id).is_none() {
            return Vec::new();
        }
        let mut found: Vec<(u64, NodeId)> = Vec::new();
        self.for_each_descendant(id, |cid, n| {
            if n.kind != Kind::Hidden && n.name.to_lowercase().contains(&q) {
                found.push((self.fair_size(cid), cid));
            }
        });
        found.sort_by_key(|&(size, _)| Reverse(size));
        found.truncate(limit);
        found
            .into_iter()
            .map(|(_, cid)| self.hit(id, cid))
            .collect()
    }

    /// Bytes per category below `id`.
    pub fn category_totals(&self, id: NodeId) -> [u64; CATEGORY_COUNT] {
        let mut out = [0u64; CATEGORY_COUNT];
        let Some(n) = self.get(id) else {
            return out;
        };
        match &n.cats {
            Some(c) => out = **c,
            None if n.kind != Kind::Hidden => out[n.category.index()] = n.size,
            None => {}
        }
        out
    }

    /// Hidden-space bytes directly below `id` (only the root can have any).
    pub fn hidden_below(&self, id: NodeId) -> u64 {
        if id == 0 {
            self.hidden
        } else {
            0
        }
    }

    /// Removes a node (after it was deleted on disk) and updates all
    /// ancestors. Returns how much smaller the scan got: the node's size,
    /// except for a file with exact clones next to it, whose blocks stay on
    /// disk (the next clone takes over its size).
    pub fn remove(&mut self, id: NodeId) -> Option<u64> {
        if id == 0 {
            return None;
        }
        self.get(id)?;
        let before = self.nodes[0].size;
        let has_clones = !self.clones.is_empty();
        let mut clones_removed = false;
        if has_clones {
            self.promote_clone(id);
            self.forget_clone(id);
        }
        let shared = self.shared(id);
        let node = &self.nodes[id as usize];
        let size = node.size;
        let items = node.items;
        let parent = node.parent;
        let cats = self.category_totals(id);
        let was_hidden = node.kind == Kind::Hidden;

        // Mark the whole subtree as removed.
        let mut stack = vec![id];
        while let Some(c) = stack.pop() {
            let n = &mut self.nodes[c as usize];
            n.removed = true;
            stack.extend_from_slice(&n.children);
            if has_clones {
                clones_removed |= self.clones.remove(&c).is_some();
                self.shared_dirs.remove(&c);
            }
        }

        if was_hidden {
            self.hidden = self.hidden.saturating_sub(size);
        }

        let p = &mut self.nodes[parent as usize];
        p.children.retain(|&c| c != id);

        // Walk up and subtract.
        let mut cur = parent;
        while cur != NO_PARENT {
            let n = &mut self.nodes[cur as usize];
            n.size = n.size.saturating_sub(size);
            n.items = n.items.saturating_sub(items);
            if let Some(c) = n.cats.as_mut() {
                for (dst, src) in c.iter_mut().zip(cats.iter()) {
                    *dst = dst.saturating_sub(*src);
                }
                n.category = dominant(c);
            }
            let up = n.parent;
            if shared > 0 {
                if let Some(s) = self.shared_dirs.get_mut(&cur) {
                    *s = s.saturating_sub(shared);
                    if *s == 0 {
                        self.shared_dirs.remove(&cur);
                    }
                }
            }
            cur = up;
        }
        if clones_removed {
            self.overlap = self.compute_overlap();
        }
        // Keep sibling order correct for every ancestor (and in the folder
        // itself, where a clone may have grown).
        self.sort_children(parent);
        for a in self.ancestors(parent) {
            let ap = self.nodes[a as usize].parent;
            if ap != NO_PARENT {
                self.sort_children(ap);
            }
        }
        Some(before.saturating_sub(self.nodes[0].size))
    }
}

/// Splits `bytes` that `counted` (sorted) and their exact clones in the same
/// folder use equally among all of them, and adds to `cuts` what each file's
/// size counts beyond its share: the full piece for a file in `counted`,
/// nothing for one of their clones (it counts its private bytes only).
/// Remainders of the division go one byte each to the first files.
fn split_fairly(
    counted: &[NodeId],
    bytes: u64,
    copies: &IdMap<Vec<NodeId>>,
    users: &mut Vec<NodeId>,
    cuts: &mut IdMap<i64>,
) {
    users.clear();
    for c in counted {
        users.push(*c);
        if let Some(cp) = copies.get(c) {
            users.extend_from_slice(cp);
        }
    }
    if users.len() < 2 || bytes == 0 {
        return;
    }
    users.sort_unstable();
    let k = users.len() as u64;
    let (base, rem) = (bytes / k, bytes % k);
    for (i, &u) in users.iter().enumerate() {
        let share = base + u64::from((i as u64) < rem);
        let cut = if counted.binary_search(&u).is_ok() {
            (bytes - share) as i64
        } else {
            -(share as i64)
        };
        *cuts.entry(u).or_default() += cut;
    }
}

pub(crate) fn dominant(cats: &[u64; CATEGORY_COUNT]) -> Category {
    let mut best = Category::Other;
    let mut best_size = 0;
    for (i, &s) in cats.iter().enumerate() {
        if s > best_size {
            best_size = s;
            best = Category::from_index(i);
        }
    }
    best
}
