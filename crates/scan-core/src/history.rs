//! The file system's change history (FSEvents on macOS), used to rescan only
//! the folders that changed since the previous scan.
//!
//! When a scan starts, [`mark`] records where the change history of the
//! scanned volumes stands: the current event id and the UUID of each volume's
//! event database. The next scan of the same folder asks for every change
//! since then ([`changes_since`]) and gets the folders in which something was
//! added, removed, renamed or written ([`Changes`]). The scanner reads only
//! those folders and takes everything else over from the previous scan
//! without touching the disk.
//!
//! Whenever the history cannot be trusted (events were dropped, a volume's
//! event database was reset, the folder itself moved, ...) [`changes_since`]
//! returns a [`Fallback`] and the scan checks every folder as before.
//!
//! Changes reach the history with a delay of up to a few seconds. A change
//! made before the mark but logged after it is simply read again next time.
//! A change made just before the history is read could be missed, so reading
//! it ends with a sync: a file is created and removed in the temp folder, and
//! the history is read until that change shows up (events arrive in order).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::scanner::ScanOptions;
use crate::tree::Tree;

/// Where the change history stood when a scan started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMark {
    /// FSEvents event id; every later change has a higher id.
    pub event_id: u64,
    /// UUIDs of the event databases of the scanned volumes, sorted. When one
    /// changes, the volume's history was reset and event ids are meaningless.
    pub volumes: Vec<[u8; 16]>,
}

/// Why a rescan could not use the change history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    /// No change history on this system or volume.
    Unsupported,
    /// The previous scan did not record where the history stood.
    NoMark,
    /// The previous scan is too old to rely on the history being complete.
    TooOld,
    /// A volume's event database is not the one the mark refers to.
    VolumeChanged,
    /// The system dropped events, or asked to rescan everything.
    Dropped,
    /// Event ids wrapped around.
    IdsWrapped,
    /// The scanned folder itself was moved, renamed or deleted.
    RootChanged,
    /// A change was reported at a path that could not be placed in the scan.
    UnknownPath,
    /// Too many folders changed for the history to save time.
    TooManyChanges,
    /// The history could not be read (in time).
    Failed,
}

/// Folders that changed since a scan, as far as the change history knows.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// Folders whose entries may have changed: read them again.
    dirty: HashSet<PathBuf>,
    /// Folders below which anything may have changed: check every folder in
    /// them (as a rescan without history does).
    deep: Vec<PathBuf>,
    /// Ancestors of the folders above, up to and including the root.
    spine: HashSet<PathBuf>,
}

/// What a folder needs according to [`Changes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeState {
    /// Nothing changed in or below it.
    Clean,
    /// Its own entries did not change, but something below it did.
    Spine,
    /// Its entries may have changed.
    Dirty,
    /// Anything below it may have changed.
    Deep,
}

impl Changes {
    /// Changes inside `root`: `dirty` folders were changed themselves, below
    /// `deep` folders anything may have changed. Paths outside `root` are
    /// ignored.
    pub fn new(
        root: &Path,
        dirty: impl IntoIterator<Item = PathBuf>,
        deep: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut changes = Changes {
            dirty: dirty.into_iter().filter(|p| p.starts_with(root)).collect(),
            deep: deep.into_iter().filter(|p| p.starts_with(root)).collect(),
            spine: HashSet::new(),
        };
        // Drop deep folders inside other deep folders.
        changes.deep.sort();
        changes.deep.dedup();
        let mut kept: Vec<PathBuf> = Vec::new();
        for d in std::mem::take(&mut changes.deep) {
            if !kept.iter().any(|k| d.starts_with(k)) {
                kept.push(d);
            }
        }
        changes.deep = kept;

        let mut spine = HashSet::new();
        for p in changes.dirty.iter().chain(changes.deep.iter()) {
            for a in p.ancestors().skip(1) {
                if !a.starts_with(root) || !spine.insert(a.to_path_buf()) {
                    break;
                }
            }
        }
        changes.spine = spine;
        changes
    }

    /// Number of folders reported as changed.
    pub fn folders(&self) -> usize {
        self.dirty.len() + self.deep.len()
    }

    pub fn is_empty(&self) -> bool {
        self.folders() == 0
    }

    pub(crate) fn state(&self, path: &Path) -> ChangeState {
        if !self.deep.is_empty() && self.deep.iter().any(|d| path.starts_with(d)) {
            ChangeState::Deep
        } else if self.dirty.contains(path) {
            ChangeState::Dirty
        } else if self.spine.contains(path) {
            ChangeState::Spine
        } else {
            ChangeState::Clean
        }
    }
}

/// Saved scans older than this are rescanned without history: the system
/// keeps a limited amount of it.
pub(crate) const MAX_AGE_NS: i64 = 30 * 24 * 3600 * 1_000_000_000;

/// More changed folders than this: give up on the history.
const MAX_FOLDERS: usize = 2_000_000;

/// More "rescan everything below" folders than this: give up on the history.
const MAX_DEEP: usize = 1_000;

/// Devices a scan with these options covers.
fn devices(root: &Path, opts: &ScanOptions) -> Vec<u64> {
    let mut devs: Vec<u64> = opts.allowed_devices.clone().unwrap_or_default();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(md) = std::fs::metadata(root) {
            devs.push(md.dev());
        }
    }
    #[cfg(not(unix))]
    let _ = root;
    devs.sort_unstable();
    devs.dedup();
    devs
}

/// Where the change history of the volumes under `root` stands now. None when
/// there is no usable history (not macOS, a volume without one, or a scan
/// that is not limited to known volumes with [`ScanOptions::allowed_devices`]).
pub fn mark(root: &Path, opts: &ScanOptions) -> Option<HistoryMark> {
    // A scan that may enter any volume could cross into network shares or
    // virtual file systems, whose changes are not in the history.
    opts.allowed_devices.as_ref()?;
    let devs = devices(root, opts);
    if devs.is_empty() {
        return None;
    }
    // The event id is taken after the UUIDs: a reset in between then shows
    // as a changed UUID next time.
    let mut volumes = Vec::with_capacity(devs.len());
    for d in devs {
        volumes.push(sys::volume_uuid(d)?);
    }
    volumes.sort_unstable();
    volumes.dedup();
    let event_id = sys::current_event_id()?;
    Some(HistoryMark { event_id, volumes })
}

/// The folders under `root` that changed since `previous` was scanned.
///
/// `now` must be taken (with [`mark`]) before calling this, so that no change
/// falls between the history read here and the next scan's mark.
pub fn changes_since(root: &Path, previous: &Tree, now: &HistoryMark) -> Result<Changes, Fallback> {
    let Some(then) = previous.history() else {
        return Err(Fallback::NoMark);
    };
    if then.volumes != now.volumes {
        return Err(Fallback::VolumeChanged);
    }
    let age = crate::scanner::now_ns().saturating_sub(previous.scanned_at());
    if !(0..=MAX_AGE_NS).contains(&age) {
        return Err(Fallback::TooOld);
    }
    if now.event_id < then.event_id {
        return Err(Fallback::IdsWrapped);
    }
    if now.event_id == then.event_id {
        return Ok(Changes::default());
    }
    let events = sys::history(root, then.event_id)?;
    let (dirty, deep) = classify(root, &events)?;
    if dirty.len() > MAX_FOLDERS || deep.len() > MAX_DEEP {
        return Err(Fallback::TooManyChanges);
    }
    Ok(Changes::new(root, dirty, deep))
}

/// Prepares a scan of `root` to use the change history: records where the
/// history stands now ([`ScanOptions::history`]) and, when
/// [`ScanOptions::previous`] holds an earlier scan of the same folder, which
/// folders changed since then ([`ScanOptions::changed`]). Returns the number
/// of changed folders, or why the history cannot be used (the scan then
/// checks every folder, as without history).
pub fn prepare(root: &Path, opts: &mut ScanOptions) -> Result<usize, Fallback> {
    opts.changed = None;
    opts.history = mark(root, opts);
    let Some(previous) = opts.previous.as_deref() else {
        return Err(Fallback::NoMark);
    };
    if !crate::scanner::can_continue(previous, root, opts) {
        return Err(Fallback::NoMark);
    }
    let Some(now) = opts.history.as_ref() else {
        return Err(Fallback::Unsupported);
    };
    let changes = changes_since(root, previous, now)?;
    let folders = changes.folders();
    opts.changed = Some(std::sync::Arc::new(changes));
    Ok(folders)
}

/// The folders under `root` that changed after event `since`, read from the
/// stored history: changed folders, and folders below which anything may
/// have changed. Used when a live stream dropped events (its own queue ran
/// over), since the stored history usually still has them. Takes the current
/// event id first, so every change up to the returned id is in the result.
pub fn folders_since(
    root: &Path,
    since: u64,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>, u64), Fallback> {
    let now = sys::current_event_id().ok_or(Fallback::Unsupported)?;
    if now < since {
        return Err(Fallback::IdsWrapped);
    }
    let events = sys::history(root, since)?;
    let (dirty, deep) = classify(root, &events)?;
    if dirty.len() > MAX_FOLDERS || deep.len() > MAX_DEEP {
        return Err(Fallback::TooManyChanges);
    }
    Ok((dirty, deep, now))
}

/// One event as reported by the system: a folder and what happened.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub path: PathBuf,
    pub flags: u32,
}

// FSEvents event flags (CoreServices/FSEvents.h).
pub(crate) const MUST_SCAN_SUBDIRS: u32 = 0x01;
pub(crate) const USER_DROPPED: u32 = 0x02;
pub(crate) const KERNEL_DROPPED: u32 = 0x04;
pub(crate) const IDS_WRAPPED: u32 = 0x08;
pub(crate) const HISTORY_DONE: u32 = 0x10;
pub(crate) const ROOT_CHANGED: u32 = 0x20;

/// Where the system volume's data lives; folders like /Users are firmlinks
/// to it, and events may be reported under either path.
const DATA_VOLUME: &str = "/System/Volumes/Data";

/// Places an event path inside `root`. Paths on the data volume are mapped to
/// their firmlinked place (/System/Volumes/Data/Users → /Users), unless the
/// scan itself is of a folder under /System/Volumes/Data.
pub(crate) fn place(root: &Path, path: &Path) -> Option<PathBuf> {
    let path = match path.strip_prefix(DATA_VOLUME) {
        Ok(rest) if !root.starts_with(DATA_VOLUME) => Path::new("/").join(rest),
        _ => path.to_path_buf(),
    };
    path.starts_with(root).then_some(path)
}

/// Splits events into changed folders and folders to rescan completely.
fn classify(root: &Path, events: &[Event]) -> Result<(Vec<PathBuf>, Vec<PathBuf>), Fallback> {
    let mut dirty = Vec::new();
    let mut deep = Vec::new();
    for e in events {
        if e.flags & (USER_DROPPED | KERNEL_DROPPED) != 0 {
            return Err(Fallback::Dropped);
        }
        if e.flags & IDS_WRAPPED != 0 {
            return Err(Fallback::IdsWrapped);
        }
        if e.flags & ROOT_CHANGED != 0 {
            return Err(Fallback::RootChanged);
        }
        if e.flags & HISTORY_DONE != 0 {
            continue;
        }
        let Some(path) = place(root, &e.path) else {
            // Parents of the root are reported when the root itself was
            // touched (WatchRoot); anything else we cannot account for.
            if root.starts_with(&e.path) {
                continue;
            }
            return Err(Fallback::UnknownPath);
        };
        if e.flags & MUST_SCAN_SUBDIRS != 0 {
            if path == root {
                return Err(Fallback::Dropped);
            }
            deep.push(path);
        } else {
            dirty.push(path);
        }
    }
    Ok((dirty, deep))
}

#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::{c_char, c_void, CStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::NonNull;
    use std::time::{Duration, Instant};

    use objc2_core_foundation::{kCFRunLoopDefaultMode, CFArray, CFRunLoop, CFString};
    use objc2_core_services::{
        kFSEventStreamCreateFlagNoDefer, kFSEventStreamCreateFlagWatchRoot, ConstFSEventStreamRef,
        FSEventStreamContext, FSEventStreamCreate, FSEventStreamEventFlags, FSEventStreamEventId,
        FSEventStreamInvalidate, FSEventStreamRelease, FSEventStreamStart, FSEventStreamStop,
        FSEventsCopyUUIDForDevice, FSEventsGetCurrentEventId,
    };

    use super::{Event, Fallback, HISTORY_DONE};

    /// Reading the history should take well under a second; give up (and
    /// rescan normally) when it takes this long.
    const TIMEOUT: Duration = Duration::from_secs(20);

    /// How long to wait for the event of the sync file.
    const SYNC_TIMEOUT: Duration = Duration::from_secs(10);

    pub fn volume_uuid(dev: u64) -> Option<[u8; 16]> {
        let dev = libc::dev_t::try_from(dev).ok()?;
        // SAFETY: plain C call; returns a retained CFUUID or NULL.
        let uuid = unsafe { FSEventsCopyUUIDForDevice(dev) }?;
        let b = uuid.uuid_bytes();
        Some([
            b.byte0, b.byte1, b.byte2, b.byte3, b.byte4, b.byte5, b.byte6, b.byte7, b.byte8,
            b.byte9, b.byte10, b.byte11, b.byte12, b.byte13, b.byte14, b.byte15,
        ])
    }

    pub fn current_event_id() -> Option<u64> {
        // SAFETY: plain C call without arguments.
        let id = unsafe { FSEventsGetCurrentEventId() };
        (id != 0).then_some(id)
    }

    #[derive(Default)]
    struct Collector {
        events: Vec<Event>,
        /// The history has been replayed.
        done: bool,
        /// Folder whose next event marks that everything up to now is in.
        sentinel: Option<PathBuf>,
        /// That event arrived.
        synced: bool,
    }

    unsafe extern "C-unwind" fn callback(
        _stream: ConstFSEventStreamRef,
        info: *mut c_void,
        count: usize,
        paths: NonNull<c_void>,
        flags: NonNull<FSEventStreamEventFlags>,
        _ids: NonNull<FSEventStreamEventId>,
    ) {
        // SAFETY: `info` is the Collector passed in the stream context, alive
        // until the stream is released; without kFSEventStreamCreateFlagUseCFTypes
        // `paths` is an array of `count` C strings and `flags` has `count`
        // entries.
        let collector = unsafe { &mut *(info as *mut Collector) };
        let paths = paths.as_ptr() as *const *const c_char;
        for i in 0..count {
            let flag = unsafe { *flags.as_ptr().add(i) };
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
            if flag & HISTORY_DONE != 0 {
                collector.done = true;
            }
            if collector.sentinel.as_ref() == Some(&path) {
                collector.synced = true;
            }
            collector.events.push(Event { path, flags: flag });
        }
    }

    /// Every event under `root` since `since`, up to the moment the history
    /// was read.
    pub fn history(root: &Path, since: u64) -> Result<Vec<Event>, Fallback> {
        // Changes reach the history with a delay: a change made just before
        // this call can arrive after the replay of the history is done. To be
        // sure everything up to now is in, a file is created and removed in
        // the temp folder (watched too) once the replay is done; events
        // arrive in order, so when that one is in, so are all before it.
        let sentinel_dir = std::env::temp_dir()
            .canonicalize()
            .map_err(|_| Fallback::Failed)?;
        let watched = [root, sentinel_dir.as_path()]
            .iter()
            .map(|p| p.to_str().map(CFString::from_str))
            .collect::<Option<Vec<_>>>()
            .ok_or(Fallback::Failed)?;
        let watched: Vec<&CFString> = watched.iter().map(|p| &**p).collect();
        let paths = CFArray::from_objects(&watched);
        let collector = Box::into_raw(Box::<Collector>::default());
        let mut context = FSEventStreamContext {
            version: 0,
            info: collector as *mut c_void,
            retain: None,
            release: None,
            copyDescription: None,
        };
        // SAFETY: the arguments are valid for the call; `context.info` lives
        // until the stream is released below.
        let stream = unsafe {
            FSEventStreamCreate(
                None,
                Some(callback),
                &mut context,
                paths.as_opaque(),
                since,
                0.0,
                kFSEventStreamCreateFlagNoDefer | kFSEventStreamCreateFlagWatchRoot,
            )
        };
        if stream.is_null() {
            // SAFETY: never handed out.
            drop(unsafe { Box::from_raw(collector) });
            return Err(Fallback::Failed);
        }
        let run_loop = CFRunLoop::current();
        // SAFETY: a static provided by CoreFoundation.
        let mode = unsafe { kCFRunLoopDefaultMode };
        let mut ok = false;
        if let (Some(run_loop), Some(mode)) = (run_loop.as_deref(), mode) {
            #[allow(deprecated)]
            // SAFETY: valid stream, run loop and mode.
            unsafe {
                objc2_core_services::FSEventStreamScheduleWithRunLoop(stream, run_loop, mode)
            };
            // SAFETY: the stream is scheduled.
            if unsafe { FSEventStreamStart(stream) } {
                let deadline = Instant::now() + TIMEOUT;
                // SAFETY: only the callback writes `done`, and it runs on this
                // thread inside run_in_mode.
                while !unsafe { (*collector).done } && Instant::now() < deadline {
                    CFRunLoop::run_in_mode(Some(mode), 0.05, true);
                }
                if unsafe { (*collector).done } {
                    let file = sentinel_dir.join(format!(
                        ".2drivescan-sync-{}-{}",
                        std::process::id(),
                        crate::scanner::now_ns()
                    ));
                    // SAFETY: the callback is not running (it only runs
                    // inside run_in_mode on this thread).
                    unsafe { (*collector).sentinel = Some(sentinel_dir.clone()) };
                    if std::fs::File::create(&file).is_ok() {
                        let _ = std::fs::remove_file(&file);
                        let deadline = Instant::now() + SYNC_TIMEOUT;
                        while !unsafe { (*collector).synced } && Instant::now() < deadline {
                            CFRunLoop::run_in_mode(Some(mode), 0.02, true);
                        }
                        ok = unsafe { (*collector).synced };
                    }
                }
                // SAFETY: the stream is started.
                unsafe { FSEventStreamStop(stream) };
            }
            // SAFETY: the stream was scheduled.
            unsafe { FSEventStreamInvalidate(stream) };
        }
        // SAFETY: created above; after this the callback no longer runs.
        unsafe { FSEventStreamRelease(stream) };
        // SAFETY: the stream that used it is gone.
        let collector = unsafe { Box::from_raw(collector) };
        if ok {
            // Leave out events of the temp folder outside the scanned folder.
            let mut events = collector.events;
            events.retain(|e| e.path.starts_with(root) || !e.path.starts_with(&sentinel_dir));
            Ok(events)
        } else {
            Err(Fallback::Failed)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod sys {
    use std::path::Path;

    use super::{Event, Fallback};

    pub fn volume_uuid(_dev: u64) -> Option<[u8; 16]> {
        None
    }

    pub fn current_event_id() -> Option<u64> {
        None
    }

    pub fn history(_root: &Path, _since: u64) -> Result<Vec<Event>, Fallback> {
        Err(Fallback::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(path: &str, flags: u32) -> Event {
        Event {
            path: PathBuf::from(path),
            flags,
        }
    }

    #[test]
    fn states_follow_the_changed_folders() {
        let root = Path::new("/r");
        let c = Changes::new(
            root,
            [PathBuf::from("/r/a/b"), PathBuf::from("/elsewhere")],
            [PathBuf::from("/r/d"), PathBuf::from("/r/d/e")],
        );
        assert_eq!(c.folders(), 2);
        assert_eq!(c.state(Path::new("/r")), ChangeState::Spine);
        assert_eq!(c.state(Path::new("/r/a")), ChangeState::Spine);
        assert_eq!(c.state(Path::new("/r/a/b")), ChangeState::Dirty);
        assert_eq!(c.state(Path::new("/r/a/b/c")), ChangeState::Clean);
        assert_eq!(c.state(Path::new("/r/x")), ChangeState::Clean);
        assert_eq!(c.state(Path::new("/r/d")), ChangeState::Deep);
        assert_eq!(c.state(Path::new("/r/d/e/f")), ChangeState::Deep);
    }

    #[test]
    fn untrusted_events_fall_back() {
        let root = Path::new("/r");
        for flag in [USER_DROPPED, KERNEL_DROPPED, IDS_WRAPPED, ROOT_CHANGED] {
            assert!(classify(root, &[ev("/r/a", flag)]).is_err());
        }
        assert_eq!(
            classify(root, &[ev("/r", MUST_SCAN_SUBDIRS)]),
            Err(Fallback::Dropped)
        );
        assert_eq!(
            classify(root, &[ev("/other", 0)]),
            Err(Fallback::UnknownPath)
        );
        let (dirty, deep) = classify(
            root,
            &[
                ev("/r/a", 0),
                ev("/r/b", MUST_SCAN_SUBDIRS),
                ev("", HISTORY_DONE),
                ev("/", 0),
            ],
        )
        .unwrap();
        assert_eq!(dirty, vec![PathBuf::from("/r/a")]);
        assert_eq!(deep, vec![PathBuf::from("/r/b")]);
    }

    #[test]
    fn data_volume_paths_are_mapped() {
        assert_eq!(
            place(Path::new("/"), Path::new("/System/Volumes/Data/Users/x")),
            Some(PathBuf::from("/Users/x"))
        );
        assert_eq!(
            place(
                Path::new("/System/Volumes/Data"),
                Path::new("/System/Volumes/Data/Users/x")
            ),
            Some(PathBuf::from("/System/Volumes/Data/Users/x"))
        );
        assert_eq!(
            place(
                Path::new("/Users/x"),
                Path::new("/System/Volumes/Data/Users/x/Documents")
            ),
            Some(PathBuf::from("/Users/x/Documents"))
        );
        assert_eq!(place(Path::new("/Users/x"), Path::new("/Users/y")), None);
    }
}

/// Rescans that use FSEvents, compared with full scans of the same folder.
#[cfg(all(test, target_os = "macos"))]
mod fsevents_tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Write;
    use std::sync::Arc;

    use super::*;
    use crate::scanner::{scan, Progress};
    use crate::tree::{Kind, NodeId};

    fn write(path: &Path, bytes: usize) {
        let mut f = fs::File::create(path).unwrap();
        f.write_all(&vec![1u8; bytes]).unwrap();
        f.sync_all().unwrap();
    }

    fn append(path: &Path, bytes: usize) {
        let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(&vec![2u8; bytes]).unwrap();
        f.sync_all().unwrap();
    }

    /// path → (kind, size, files below, file date); folder dates left out.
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

    /// Fails with the entries that differ.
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

    fn sample() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["a/b/c", "a/keep", "big/x/y", "gone/deep", "moves", "same"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        for i in 0..20 {
            write(&root.join(format!("big/x/y/f{i}.bin")), 4096 * (i + 1));
        }
        write(&root.join("a/b/c/grow.log"), 10_000);
        write(&root.join("a/keep/k.txt"), 5_000);
        write(&root.join("gone/deep/old.dat"), 50_000);
        write(&root.join("moves/m.txt"), 7_000);
        write(&root.join("same/s.txt"), 3_000);
        write(&root.join("top.txt"), 1_000);
        (dir, root)
    }

    /// Saves and loads the scan, as the app does between scans.
    fn through_disk(tree: &Tree, dir: &Path) -> Tree {
        let file = dir.join("scan.2ds");
        crate::store::save(tree, &file, 0).unwrap();
        crate::store::load(&file).unwrap()
    }

    fn incremental(root: &Path, previous: Tree) -> (Result<usize, Fallback>, Tree, Progress) {
        let mut opts = ScanOptions {
            previous: Some(Arc::new(previous)),
            ..on_volume(root)
        };
        let prepared = prepare(root, &mut opts);
        let progress = Progress::new();
        let tree = scan(root, &opts, &progress).unwrap();
        (prepared, tree, progress)
    }

    fn full(root: &Path) -> Tree {
        scan(root, &on_volume(root), &Progress::new()).unwrap()
    }

    /// Options that keep a scan on the volume of `root`, as the app does.
    fn on_volume(root: &Path) -> ScanOptions {
        use std::os::unix::fs::MetadataExt;
        ScanOptions {
            allowed_devices: Some(vec![fs::metadata(root).unwrap().dev()]),
            ..Default::default()
        }
    }

    #[test]
    fn scans_that_may_cross_volumes_record_no_mark() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let tree = scan(&root, &ScanOptions::default(), &Progress::new()).unwrap();
        assert!(tree.history().is_none());
    }

    #[test]
    fn rescan_reads_only_changed_folders_and_matches_a_full_scan() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let saves = tempfile::tempdir().unwrap();
        let first = full(&root);
        let mark = first.history().cloned().expect("scan records the mark");
        let first = through_disk(&first, saves.path());
        assert_eq!(first.history(), Some(&mark), "mark survives saving");

        // A file grows without its folder changing: a check of folder dates
        // alone misses this.
        append(&root.join("a/b/c/grow.log"), 100_000);
        // New, removed, renamed and moved entries.
        write(&root.join("a/b/new.txt"), 20_000);
        fs::remove_dir_all(root.join("gone")).unwrap();
        fs::rename(root.join("big/x"), root.join("big/renamed")).unwrap();
        fs::rename(root.join("moves/m.txt"), root.join("a/keep/m.txt")).unwrap();
        fs::create_dir_all(root.join("fresh/sub")).unwrap();
        write(&root.join("fresh/sub/n.bin"), 30_000);
        fs::remove_file(root.join("top.txt")).unwrap();

        let (prepared, second, progress) = incremental(&root, first);
        let changed = prepared.expect("history should be usable");
        assert!(changed > 0);
        assert_same(&second, &full(&root), "rescan");
        // Untouched folders were not read again.
        let p = progress.snapshot();
        assert!(p.reused > 0, "{p:?}");
        assert!(p.changed < 12, "{p:?}");
        assert!(second.history().unwrap().event_id > mark.event_id);
    }

    #[test]
    fn rescan_without_changes_reads_nothing() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        // Changes reach the history with a delay; let those of making the
        // sample arrive first, or they count as changes after the scan.
        sys::history(&root, sys::current_event_id().unwrap()).unwrap();
        let first = full(&root);
        let (prepared, second, progress) = incremental(&root, first);
        prepared.expect("history should be usable");
        assert_same(&second, &full(&root), "rescan");
        assert_eq!(progress.snapshot().changed, 0);
    }

    #[test]
    fn repeated_rescans_stay_correct() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let mut tree = full(&root);
        for round in 0..4 {
            let dir = root.join(format!("round{round}"));
            fs::create_dir_all(dir.join("inner")).unwrap();
            write(&dir.join("inner/r.bin"), 9_000 * (round + 1));
            append(&root.join("same/s.txt"), 1_000);
            if round > 0 {
                fs::remove_dir_all(root.join(format!("round{}", round - 1))).unwrap();
            }
            let (prepared, next, _) = incremental(&root, tree);
            prepared.expect("history should be usable");
            assert_same(&next, &full(&root), &format!("round {round}"));
            tree = next;
        }
    }

    #[test]
    fn untrusted_history_falls_back_to_a_checked_rescan() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let first = full(&root);
        let mut mark = first.history().cloned().unwrap();
        mark.volumes[0][0] ^= 0xff;
        let first = first.with_history(Some(mark));
        write(&root.join("same/new.txt"), 2_000);
        let (prepared, second, _) = incremental(&root, first);
        assert_eq!(prepared, Err(Fallback::VolumeChanged));
        assert_same(&second, &full(&root), "rescan");

        let unmarked = full(&root).with_history(None);
        let (prepared, _, _) = incremental(&root, unmarked);
        assert_eq!(prepared, Err(Fallback::NoMark));
    }

    /// The startup disk is two volumes (system and data); both need a
    /// history for a whole-disk scan to use it.
    #[test]
    fn startup_disk_has_a_history_mark() {
        use std::os::unix::fs::MetadataExt;
        let devs = ["/", "/System/Volumes/Data"]
            .iter()
            .filter_map(|p| fs::metadata(p).ok().map(|m| m.dev()))
            .collect();
        let opts = ScanOptions {
            allowed_devices: Some(devs),
            ..Default::default()
        };
        let mark = mark(Path::new("/"), &opts).expect("startup disk history");
        assert!(!mark.volumes.is_empty());
    }

    /// A scan of the whole startup disk watches "/": changes on the data
    /// volume (here the temp folder, under the /private firmlink) must land
    /// at the path the scanner walks.
    #[test]
    fn whole_disk_history_places_changes_where_the_scan_sees_them() {
        let _quiet = crate::BUSY_FS.read().unwrap_or_else(|e| e.into_inner());
        let (_dir, root) = sample();
        let before = sys::current_event_id().unwrap();
        write(&root.join("a/keep/disk.txt"), 1_000);
        let events = sys::history(Path::new("/"), before).unwrap();
        let placed: Vec<PathBuf> = events
            .iter()
            .filter(|e| e.flags & HISTORY_DONE == 0)
            .filter_map(|e| place(Path::new("/"), &e.path))
            .collect();
        assert!(
            placed.contains(&root.join("a/keep")),
            "{root:?} not in {events:?}"
        );
    }
}
