//! Keeps the open scan up to date while the app runs ("Keep scan up to
//! date" in Settings; macOS). A watcher follows the file system's changes
//! below the scanned folder; once they settle, the changed folders are read
//! again and the open tree is patched in place (see `scan_core::live`), so
//! the folder that is open, the selection and the Collector stay as they
//! are. Refreshes never run while a scan, a duplicate search or a move to
//! the Trash is running.
//!
//! A refreshed scan keeps the date of the scan it came from, so saving it
//! does not move the last real scan aside: "Changes" still compares with
//! that. It is saved at most every few minutes (and when the app closes),
//! with its history mark moved forward, so the next start reads only what
//! changed since the last refresh.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use scan_core::live::{self, Batch, Batcher, RefreshReport, Watcher};
use scan_core::{Fallback, Progress, ScanOptions, Tree, TreeStats};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::volumes::{self, Volume};
use crate::{AppState, CmdResult};

/// No new change for this long: the changes have settled.
const QUIET: Duration = Duration::from_secs(3);
/// Refresh at the latest this long after the first change, even when more
/// keep coming (a download, a build).
const MAX_WAIT: Duration = Duration::from_secs(15);
/// How long the system gathers events before handing them over.
const LATENCY: Duration = Duration::from_secs(1);
/// A refreshed scan is saved at most this often (saving a whole disk takes
/// most of a second).
const SAVE_EVERY: Duration = Duration::from_secs(120);
/// How often the split of hidden space into other volumes is asked again
/// (it runs `diskutil`).
const PARTS_EVERY: Duration = Duration::from_secs(300);
/// While something else runs, look again this often.
const BUSY_RETRY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct LiveState {
    /// The "Keep scan up to date" setting (sent by the UI at start).
    enabled: AtomicBool,
    session: Mutex<Option<Session>>,
    /// Moves to the Trash running now.
    trashing: AtomicUsize,
    /// A refresh changed the open scan since it was last saved.
    unsaved: AtomicBool,
    /// The last status sent to the UI.
    status: Mutex<Option<LiveStatus>>,
}

/// Watching one open scan.
struct Session {
    shared: Arc<Shared>,
    _watcher: Watcher,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.progress.cancel();
        self.shared.wake.notify_all();
    }
}

struct Shared {
    batcher: Mutex<Batcher>,
    wake: Condvar,
    stop: AtomicBool,
    /// The UI asked for a full check ("Refresh" after the change stream
    /// lost track).
    full_check: AtomicBool,
    /// Cancels reading when the session ends.
    progress: Progress,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    /// Watching; the scan shows what is on disk.
    Idle,
    /// Reading changed folders.
    Updating,
    /// The change stream lost track: the scan may be out of date until the
    /// user asks for a full check.
    Stale,
    /// Not watching (setting off, no scan open, or not supported).
    Off,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct LiveStatus {
    state: Phase,
    /// Why the scan is stale (see `scan_core::Fallback`).
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize, Clone)]
struct RefreshedEvent {
    stats: TreeStats,
    volume: Option<Volume>,
    /// Folders read again.
    folders: usize,
    added: usize,
    removed: usize,
    changed: usize,
    /// How long the refresh took.
    elapsed_ms: u64,
}

fn emit_status(app: &AppHandle, state: Phase, reason: Option<String>) {
    let status = LiveStatus { state, reason };
    let live = &app.state::<AppState>().live;
    if let Ok(mut s) = live.status.lock() {
        *s = Some(status.clone());
    }
    let _ = app.emit("live-status", status);
}

/// Stops watching (the open scan is replaced or closed, or the setting was
/// switched off). A refresh that is running finds the tree changed and
/// drops its result.
pub fn stop(state: &AppState) {
    let old = state.live.session.lock().ok().and_then(|mut s| s.take());
    drop(old);
}

/// Folders where the app itself writes: its saved scans, its web view's
/// storage, and the temp folder (the change history's sync file). Changes
/// there never start a refresh, or saving a refreshed scan of the home
/// folder would start the next one.
fn own_folders(app: &AppHandle) -> Vec<PathBuf> {
    let p = app.path();
    let mut out: Vec<PathBuf> = [
        p.app_local_data_dir(),
        p.app_data_dir(),
        p.app_cache_dir(),
        p.app_config_dir(),
        p.app_log_dir(),
    ]
    .into_iter()
    .flatten()
    .collect();
    if let Ok(home) = p.home_dir() {
        let id = &app.config().identifier;
        for dir in ["Library/WebKit", "Library/Caches", "Library/HTTPStorages"] {
            out.push(home.join(dir).join(id));
        }
        out.push(
            home.join("Library/Saved Application State")
                .join(format!("{id}.savedState")),
        );
    }
    out.push(std::env::temp_dir());
    out.into_iter()
        .map(|d| d.canonicalize().unwrap_or(d))
        .collect()
}

/// Starts watching the open scan, when the setting is on and the system
/// supports it. Changes made since the scan started (while it ran, or since
/// a saved scan was made) are caught up first.
pub fn start(app: &AppHandle) {
    let state = app.state::<AppState>();
    if !state.live.enabled.load(Ordering::Relaxed) || !Watcher::supported() {
        emit_status(app, Phase::Off, None);
        return;
    }
    stop(&state);
    let gen = state.tree_gen.load(Ordering::Relaxed);
    let info = crate::with_tree(&state, |t| {
        Ok((
            t.root_path().to_path_buf(),
            t.is_complete(),
            t.history().cloned(),
            t.excluded().to_vec(),
        ))
    });
    let Ok((root, complete, mark, excluded)) = info else {
        emit_status(app, Phase::Off, None);
        return;
    };
    if !complete {
        emit_status(app, Phase::Off, None);
        return;
    }
    let mut opts = volumes::plan_for(&root).opts;
    opts.excluded = excluded;
    // Catch up from the scan's history mark when it still applies.
    let since = mark
        .filter(|m| {
            scan_core::history::mark(&root, &opts).is_some_and(|now| now.volumes == m.volumes)
        })
        .map(|m| m.event_id);
    // Where a replay of the history starts if the stream drops events
    // before the first refresh.
    let start_id = since.or_else(Watcher::current_event_id).unwrap_or(0);
    let shared = Arc::new(Shared {
        batcher: Mutex::new(Batcher::new(&root, own_folders(app)).starting_at(start_id)),
        wake: Condvar::new(),
        stop: AtomicBool::new(false),
        full_check: AtomicBool::new(false),
        progress: Progress::new(),
    });
    let sink = shared.clone();
    let watcher = Watcher::start(&root, since, LATENCY, move |events| {
        if let Ok(mut b) = sink.batcher.lock() {
            b.add(&events, Instant::now());
        }
        sink.wake.notify_one();
    });
    let Some(watcher) = watcher else {
        emit_status(app, Phase::Off, None);
        return;
    };
    let worker = {
        let (app, shared) = (app.clone(), shared.clone());
        std::thread::Builder::new()
            .name("live-refresh".into())
            .spawn(move || run(app, shared, root, opts, gen))
    };
    if worker.is_err() {
        emit_status(app, Phase::Off, None);
        return;
    }
    if let Ok(mut s) = state.live.session.lock() {
        *s = Some(Session {
            shared,
            _watcher: watcher,
        });
    }
    emit_status(app, Phase::Idle, None);
}

/// Something that must not run at the same time as a refresh is running.
fn busy(state: &AppState) -> bool {
    state.active.lock().map(|a| a.is_some()).unwrap_or(true)
        || state.dup.lock().map(|d| d.is_some()).unwrap_or(true)
        || state.live.trashing.load(Ordering::Relaxed) > 0
}

/// The refresh loop of one session.
fn run(app: AppHandle, shared: Arc<Shared>, root: PathBuf, opts: ScanOptions, gen: u64) {
    let state = app.state::<AppState>();
    let mut last_save = Instant::now();
    let mut stale: Option<String> = None;
    let mut parts: Option<(Instant, Vec<(String, u64)>)> = None;
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut b) = shared.batcher.lock() else {
            return;
        };
        let full = shared.full_check.load(Ordering::Relaxed);
        let now = Instant::now();
        let save_in = state
            .live
            .unsaved
            .load(Ordering::Relaxed)
            .then(|| (last_save + SAVE_EVERY).saturating_duration_since(now));
        let refresh_in = if full {
            Some(Duration::ZERO)
        } else {
            b.wait(now, QUIET, MAX_WAIT)
        };
        let due = |d: Option<Duration>| d.is_some_and(|d| d.is_zero());
        if !due(refresh_in) && !due(save_in) {
            let wait = [refresh_in, save_in]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(Duration::from_secs(3600));
            drop(shared.wake.wait_timeout(b, wait));
            continue;
        }
        if busy(&state) {
            drop(shared.wake.wait_timeout(b, BUSY_RETRY));
            continue;
        }
        if !due(refresh_in) {
            // Only saving is due.
            drop(b);
            crate::resave_current(&app);
            state.live.unsaved.store(false, Ordering::Relaxed);
            last_save = Instant::now();
            continue;
        }
        let lost = b.take_lost();
        let since = b.replay_from();
        let mut batch = b.take();
        drop(b);
        if let Some(why) = lost {
            // The stream's own queue ran over (a burst of changes): the
            // stored history usually still has every change. Otherwise the
            // user is asked to let every folder be checked.
            let recovered = match why {
                Fallback::Dropped => live::recover(&root, since).ok(),
                _ => None,
            };
            match recovered {
                Some(r) => {
                    batch.dirty.extend(r.dirty);
                    batch.deep.extend(r.deep);
                    batch.event_id = batch.event_id.max(r.event_id);
                }
                None => {
                    stale = Some(format!("{why:?}"));
                    emit_status(&app, Phase::Stale, stale.clone());
                }
            }
        }
        if full {
            shared.full_check.store(false, Ordering::Relaxed);
            batch = Batch {
                event_id: batch.event_id,
                ..Batch::everything(&root)
            };
        }
        emit_status(&app, Phase::Updating, None);
        let started = Instant::now();
        // While changes may be missing, the history mark stays where it is,
        // so the next start still reads them from the history.
        let complete = stale.is_none() || full;
        let refreshed = refresh(
            &app, &shared, &root, &batch, &opts, gen, complete, &mut parts,
        );
        let Some((report, volume)) = refreshed else {
            return; // The open scan changed or the session ended.
        };
        if full && report.retry.is_empty() {
            stale = None;
        }
        if report.root_gone {
            stale = Some("RootChanged".into());
        }
        if report.changed_tree() {
            state.live.unsaved.store(true, Ordering::Relaxed);
        }
        let stats = crate::with_tree(&state, |t| Ok(t.stats()));
        if let Ok(stats) = stats {
            let _ = app.emit(
                "scan-refreshed",
                RefreshedEvent {
                    stats,
                    volume,
                    folders: report.folders,
                    added: report.added,
                    removed: report.removed,
                    changed: report.changed,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                },
            );
        }
        match &stale {
            Some(why) => emit_status(&app, Phase::Stale, Some(why.clone())),
            None => emit_status(&app, Phase::Idle, None),
        }
    }
}

/// One refresh: reads the folders of `batch` (and what turns up while doing
/// so), patches the tree, maps changed clones, and updates hidden space and
/// the history mark (only when `complete`: no change can be missing). The
/// tree is only locked to plan and to patch. None when the open scan was
/// replaced meanwhile.
#[allow(clippy::too_many_arguments)]
fn refresh(
    app: &AppHandle,
    shared: &Shared,
    root: &Path,
    batch: &Batch,
    opts: &ScanOptions,
    gen: u64,
    complete: bool,
    parts: &mut Option<(Instant, Vec<(String, u64)>)>,
) -> Option<(RefreshReport, Option<Volume>)> {
    let state = app.state::<AppState>();
    let current = || state.tree_gen.load(Ordering::Relaxed) == gen;
    let mut report = RefreshReport::default();
    let mut next = batch.clone();
    for _ in 0..live::MAX_ROUNDS {
        let plan = crate::with_tree(&state, |t| Ok(t.refresh_plan(&next))).ok()?;
        let read = live::read(plan, opts, &shared.progress);
        if shared.progress.is_cancelled() {
            return None;
        }
        let round = with_tree_mut(&state, |t| current().then(|| t.apply_refresh(read)))?;
        next.dirty = round.retry.clone();
        next.deep.clear();
        report.merge(round);
        if next.dirty.is_empty() || report.root_gone {
            break;
        }
    }
    if report.clones_changed {
        if let Ok(Some(plan)) = crate::with_tree(&state, |t| Ok(t.clone_plan())) {
            if let Some(mapped) = live::map_clones(plan, &shared.progress) {
                with_tree_mut(&state, |t| current().then(|| t.apply_clones(mapped)))?;
            }
        }
    }
    // The volume's used space changed too: hidden space follows.
    let volume = volumes::plan_for(root).volume;
    if let Some(v) = &volume {
        let fresh = parts
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < PARTS_EVERY);
        if !fresh {
            *parts = Some((Instant::now(), volumes::hidden_parts(v)));
        }
        let split = parts.as_ref().map(|(_, p)| p.as_slice()).unwrap_or(&[]);
        with_tree_mut(&state, |t| {
            current().then(|| update_hidden_space(t, v, split))
        })?;
    }
    if complete && report.retry.is_empty() && !report.root_gone {
        with_tree_mut(&state, |t| {
            current().then(|| t.advance_history(batch.event_id))
        })?;
    }
    Some((report, volume))
}

fn with_tree_mut<T>(state: &AppState, f: impl FnOnce(&mut Tree) -> Option<T>) -> Option<T> {
    let mut guard = state.tree.write().ok()?;
    f(guard.as_mut()?)
}

/// Sets the hidden space of a whole-volume scan from the volume's used
/// space now (as `add_hidden_space` does after a scan).
fn update_hidden_space(tree: &mut Tree, v: &Volume, parts: &[(String, u64)]) {
    let used = v.total.saturating_sub(v.available);
    let stats = tree.stats();
    let files = stats
        .size
        .saturating_sub(stats.hidden)
        .saturating_sub(stats.overlap);
    let hidden = used.saturating_sub(files);
    let hidden = if hidden > 64 * 1024 * 1024 && hidden > used / 200 {
        hidden
    } else {
        0
    };
    tree.set_hidden_space(hidden, parts);
}

/// A move to the Trash is running while this is held: no refresh starts.
pub struct TrashGuard<'a>(&'a LiveState);

impl Drop for TrashGuard<'_> {
    fn drop(&mut self) {
        self.0.trashing.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn trashing(state: &AppState) -> TrashGuard<'_> {
    state.live.trashing.fetch_add(1, Ordering::Relaxed);
    TrashGuard(&state.live)
}

/// Saves a refreshed scan that was not saved yet (the app is closing).
pub fn save_pending(app: &AppHandle) {
    let state = app.state::<AppState>();
    stop(&state);
    if state.live.unsaved.swap(false, Ordering::Relaxed) {
        crate::resave_current(app);
    }
}

/// The scan was saved by someone else (after a move to the Trash).
pub fn saved(state: &AppState) {
    state.live.unsaved.store(false, Ordering::Relaxed);
}

/// Switches "Keep scan up to date" on or off.
#[tauri::command(async)]
pub fn set_live_refresh(app: AppHandle, state: State<'_, AppState>, enabled: bool) {
    let was = state.live.enabled.swap(enabled, Ordering::Relaxed);
    let running = state.live.session.lock().is_ok_and(|s| s.is_some());
    if enabled && (!was || !running) && !busy_scanning(&state) {
        let has_tree = state.tree.read().is_ok_and(|t| t.is_some());
        if has_tree {
            start(&app);
        }
    } else if !enabled {
        stop(&state);
        emit_status(&app, Phase::Off, None);
    }
}

fn busy_scanning(state: &AppState) -> bool {
    state.active.lock().map(|a| a.is_some()).unwrap_or(true)
}

/// Has the open scan read the folder `dir` again now, and once more after
/// `later`: a tool changed a file there (a disk image that gives space back
/// after a cleanup) and the change stream may not report it right away.
/// Does nothing while the scan is not kept up to date.
pub fn recheck(app: &AppHandle, dir: PathBuf, later: Duration) {
    let queue = |app: &AppHandle, dir: &Path| {
        let state = app.state::<AppState>();
        let Ok(session) = state.live.session.lock() else {
            return;
        };
        if let Some(s) = session.as_ref() {
            if let Ok(mut b) = s.shared.batcher.lock() {
                b.requeue(vec![dir.to_path_buf()], Instant::now());
            }
            s.shared.wake.notify_all();
        }
    };
    queue(app, &dir);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(later);
        queue(&app, &dir);
    });
}

/// Checks every folder of the open scan for changes (after the change
/// stream lost track), in the background.
#[tauri::command]
pub fn refresh_now(state: State<'_, AppState>) -> CmdResult<()> {
    let session = state.live.session.lock().map_err(|_| "state poisoned")?;
    let s = session.as_ref().ok_or("not watching the open scan")?;
    s.shared.full_check.store(true, Ordering::Relaxed);
    s.shared.wake.notify_all();
    Ok(())
}

/// The last status sent (the UI asks when it shows a scan).
#[tauri::command]
pub fn live_status(state: State<'_, AppState>) -> Option<LiveStatus> {
    state.live.status.lock().ok().and_then(|s| s.clone())
}
