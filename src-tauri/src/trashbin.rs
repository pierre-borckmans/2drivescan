//! The Trash itself: how much it holds (measured on disk, not taken from the
//! scan) and emptying it.
//!
//! Emptying the Trash is the only time the app deletes the user's files for
//! good, and it only happens after the user clicked "Empty Trash" and
//! confirmed. Everything else the app removes goes to the Trash.
//!
//! - macOS: Finder empties the Trash (`tell application "Finder" to empty
//!   trash`), the same as the user choosing Finder > Empty Trash. That covers
//!   the Trash on every volume and in iCloud Drive, and Finder deals with
//!   locked items and items owned by someone else. The first time, macOS asks
//!   the user to let 2DriveScan control Finder.
//! - Windows: the shell empties the Recycle Bin on every drive.
//! - Linux: every trash folder of the freedesktop.org spec (home and mounted
//!   drives) is purged through the `trash` crate.

use std::path::{Path, PathBuf};

use scan_core::{NodeId, Tree};
use serde::Serialize;

/// Error the UI recognizes: macOS did not let the app control Finder.
pub const AUTOMATION_DENIED: &str = "automation_denied";

/// What the Trash holds.
#[derive(Serialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrashUsage {
    /// Disk space the items take (allocated blocks).
    pub bytes: u64,
    /// Items as the user sees them in the Trash (top-level entries).
    pub items: u64,
}

impl std::ops::AddAssign for TrashUsage {
    fn add_assign(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.items += other.items;
    }
}

/// Files the system keeps in a Trash folder for itself; they are not items
/// the user put there.
const BOOKKEEPING: &[&str] = &[".DS_Store", ".localized", "desktop.ini"];

/// The space the contents of `dir` take and the number of entries directly
/// in it. Symbolic links are not followed.
pub fn measure(dir: &Path) -> std::io::Result<TrashUsage> {
    let mut usage = TrashUsage::default();
    for entry in std::fs::read_dir(dir)?.flatten() {
        if BOOKKEEPING.iter().any(|b| entry.file_name() == **b) {
            continue;
        }
        usage.items += 1;
        usage.bytes += disk_size(&entry.path());
    }
    Ok(usage)
}

/// Allocated size of a file or folder and everything in it.
fn disk_size(path: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        total += allocated(&meta);
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
    }
    total
}

#[cfg(unix)]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    if meta.is_dir() {
        0
    } else {
        meta.len()
    }
}

/// Children of the Trash folders in `tree` that no longer exist on disk:
/// after emptying, these are removed from the open scan. Items the Trash
/// still holds (emptying failed for them) stay.
pub fn gone_children(tree: &Tree, folders: &[PathBuf]) -> Vec<NodeId> {
    let mut out = Vec::new();
    for folder in folders {
        let Some(id) = tree.find_path(folder) else {
            continue;
        };
        let Some(node) = tree.get(id) else { continue };
        for &c in &node.children {
            let Some(child) = tree.get(c) else { continue };
            if child.kind == scan_core::Kind::Hidden {
                continue;
            }
            let path = folder.join(&*child.name);
            if matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                out.push(c);
            }
        }
    }
    out
}

// ------------------------------------------------------------------ macOS

/// Folders whose contents are the Trash: the home Trash and the Trash of
/// this user on other volumes.
#[cfg(target_os = "macos")]
pub fn folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = home {
        out.push(home.join(".Trash"));
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if let Ok(rd) = std::fs::read_dir("/Volumes") {
        for e in rd.flatten() {
            // The startup disk shows up here as a link to `/`.
            if e.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            out.push(e.path().join(".Trashes").join(uid.to_string()));
        }
    }
    out.retain(|p| p.is_dir());
    out
}

#[cfg(target_os = "macos")]
pub fn usage(home: Option<&Path>) -> Result<TrashUsage, String> {
    let mut total = TrashUsage::default();
    for (i, folder) in folders(home).iter().enumerate() {
        match measure(folder) {
            Ok(u) => total += u,
            // The home Trash must be readable (it needs Full Disk Access);
            // a volume whose Trash cannot be read is left out.
            Err(e) if i == 0 && home.is_some() => return Err(e.to_string()),
            Err(_) => {}
        }
    }
    Ok(total)
}

#[cfg(target_os = "macos")]
pub fn empty() -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            // Emptying a big Trash takes longer than Apple Events wait by
            // default (two minutes).
            "with timeout of 86400 seconds",
            "-e",
            "tell application \"Finder\" to empty trash",
            "-e",
            "end timeout",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    // errAEEventNotPermitted: the user did not allow controlling Finder.
    if err.contains("-1743") {
        return Err(AUTOMATION_DENIED.into());
    }
    Err(osascript_error(&err))
}

/// The readable part of an osascript error ("0:30: execution error: <text> (-128)").
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn osascript_error(stderr: &str) -> String {
    let text = stderr.trim();
    let text = text
        .split_once("execution error: ")
        .map_or(text, |(_, rest)| rest);
    match text.rsplit_once(" (") {
        Some((msg, code)) if code.ends_with(')') && !msg.is_empty() => msg.trim().to_string(),
        _ => text.to_string(),
    }
}

// ------------------------------------------------------------------ Windows

/// Folders whose contents are the Recycle Bin: this user's folder in
/// `$Recycle.Bin` on every drive (others' folders cannot be read).
#[cfg(target_os = "windows")]
pub fn folders(_home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for letter in b'A'..=b'Z' {
        let bin = PathBuf::from(format!("{}:\\$Recycle.Bin", letter as char));
        let Ok(rd) = std::fs::read_dir(&bin) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && std::fs::read_dir(&p).is_ok() {
                out.push(p);
            }
        }
    }
    out
}

#[cfg(target_os = "windows")]
pub fn usage(_home: Option<&Path>) -> Result<TrashUsage, String> {
    use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    // SAFETY: a null root means every drive; `info` is a valid, sized struct.
    let hr = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
    if hr < 0 {
        return Err(format!("could not read the Recycle Bin (0x{hr:08X})"));
    }
    Ok(TrashUsage {
        bytes: info.i64Size.max(0) as u64,
        items: info.i64NumItems.max(0) as u64,
    })
}

#[cfg(target_os = "windows")]
pub fn empty() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND,
    };
    // SAFETY: no owner window, a null root (every drive) and plain flags.
    let hr = unsafe {
        SHEmptyRecycleBinW(
            std::ptr::null_mut(),
            std::ptr::null(),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
    };
    // It also fails when the Recycle Bin was already empty.
    if hr < 0 && usage(None).map_or(true, |u| u.items > 0) {
        return Err(format!("could not empty the Recycle Bin (0x{hr:08X})"));
    }
    Ok(())
}

// ------------------------------------------------------------------ Linux and other Unix

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn bins() -> Vec<PathBuf> {
    trash::os_limited::trash_folders()
        .map(|s| s.into_iter().collect())
        .unwrap_or_default()
}

/// Folders whose contents are the Trash: `files` and `info` of every trash
/// folder (the home Trash and those on mounted drives).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn folders(_home: Option<&Path>) -> Vec<PathBuf> {
    bins()
        .into_iter()
        .flat_map(|b| [b.join("files"), b.join("info")])
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn usage(_home: Option<&Path>) -> Result<TrashUsage, String> {
    let mut total = TrashUsage::default();
    for bin in bins() {
        if let Ok(u) = measure(&bin.join("files")) {
            total += u;
        }
    }
    Ok(total)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn empty() -> Result<(), String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    trash::os_limited::purge_all(items).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_counts_items_and_their_space() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path();
        std::fs::write(trash.join("movie.mov"), vec![1u8; 100_000]).unwrap();
        std::fs::create_dir_all(trash.join("old project/src")).unwrap();
        std::fs::write(trash.join("old project/src/a.rs"), vec![2u8; 50_000]).unwrap();
        std::fs::write(trash.join("old project/b.txt"), vec![3u8; 10_000]).unwrap();
        // Bookkeeping files are not items.
        std::fs::write(trash.join(".DS_Store"), vec![0u8; 6_000]).unwrap();

        let u = measure(trash).unwrap();
        assert_eq!(u.items, 2);
        // At least the bytes written, at most a little more (blocks, folders).
        assert!(u.bytes >= 160_000, "{u:?}");
        assert!(u.bytes < 160_000 + 64 * 1024, "{u:?}");

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(measure(empty.path()).unwrap(), TrashUsage::default());
        assert!(measure(&trash.join("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn measure_does_not_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big");
        std::fs::write(&big, vec![1u8; 1_000_000]).unwrap();
        let trash = dir.path().join("trash");
        std::fs::create_dir(&trash).unwrap();
        std::os::unix::fs::symlink(&big, trash.join("link")).unwrap();
        let u = measure(&trash).unwrap();
        assert_eq!(u.items, 1);
        assert!(u.bytes < 100_000, "{u:?}");
    }

    #[test]
    fn gone_children_are_the_ones_deleted_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let trash = root.join(".Trash");
        std::fs::create_dir_all(trash.join("folder")).unwrap();
        std::fs::write(trash.join("folder/inner"), vec![1u8; 40_000]).unwrap();
        std::fs::write(trash.join("a.bin"), vec![2u8; 30_000]).unwrap();
        std::fs::write(trash.join("locked.bin"), vec![3u8; 20_000]).unwrap();
        std::fs::write(root.join("keep.bin"), vec![4u8; 10_000]).unwrap();
        let mut tree =
            scan_core::scan(root, &Default::default(), &scan_core::Progress::new()).unwrap();
        let before = tree.stats();

        // "Emptying" leaves one item behind.
        std::fs::remove_dir_all(trash.join("folder")).unwrap();
        std::fs::remove_file(trash.join("a.bin")).unwrap();

        let folders = vec![trash.clone(), root.join("not there")];
        let gone = gone_children(&tree, &folders);
        let mut names: Vec<String> = gone
            .iter()
            .map(|&id| tree.get(id).unwrap().name.to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["a.bin", "folder"]);

        for id in gone {
            tree.remove(id).unwrap();
        }
        let after = tree.stats();
        assert!(after.size < before.size);
        assert!(before.size - after.size >= 70_000);
        let trash_id = tree.find_path(&trash).unwrap();
        let left: Vec<&str> = tree
            .get(trash_id)
            .unwrap()
            .children
            .iter()
            .map(|&c| &*tree.get(c).unwrap().name)
            .collect();
        assert_eq!(left, ["locked.bin"]);
        assert!(tree.find_path(&root.join("keep.bin")).is_some());
    }

    #[test]
    fn osascript_errors_read_well() {
        assert_eq!(
            osascript_error(
                "0:52: execution error: Finder got an error: Something broke. (-10000)\n"
            ),
            "Finder got an error: Something broke."
        );
        assert_eq!(osascript_error("plain"), "plain");
    }
}
