//! Space macOS keeps outside of any file a scan can see: local APFS snapshots
//! and purgeable space. Read-only: the app never deletes snapshots (that is
//! permanent), it only explains them and points to the safe way to free them.
//!
//! What macOS exposes, and what it does not:
//! - `diskutil apfs listSnapshots -plist` lists a volume's snapshots with name,
//!   XID and a "Purgeable" flag, but no size. No public API reports how much
//!   space a single snapshot holds, so the app shows no snapshot sizes.
//! - Purgeable space is the difference between the "available for important
//!   usage" and the plain "available" capacity of the volume (the numbers
//!   Finder uses). It covers purgeable snapshots, caches and iCloud copies that
//!   macOS frees on demand.

use std::path::Path;

use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize)]
pub struct SpaceDetails {
    /// Bytes macOS can free on demand (macOS only).
    pub purgeable: Option<u64>,
    /// Local snapshots of the volume (and, for the startup disk, of its data
    /// volume), oldest first. `None` when they could not be read.
    pub snapshots: Option<Vec<Snapshot>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Snapshot {
    pub name: String,
    pub kind: SnapshotKind,
    /// Local date and time from the name ("2026-11-23T10:15:30"), when the
    /// name carries one (Time Machine does).
    pub date: Option<String>,
    /// macOS may delete it by itself when space runs low.
    pub purgeable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    /// Local Time Machine snapshot (`com.apple.TimeMachine.<date>.local`).
    TimeMachine,
    /// A backup on a Time Machine backup disk (`….backup`).
    TimeMachineBackup,
    /// Made by a macOS update (`com.apple.os.update-…`).
    Update,
    /// The sealed system snapshot macOS is running from. Its files are part
    /// of the scan, so it is not extra space.
    System,
    Other,
}

/// What kind of snapshot a name stands for. `booted` is the snapshot mounted
/// as the running system, if any.
pub fn classify(name: &str, booted: Option<&str>) -> SnapshotKind {
    if booted == Some(name) {
        SnapshotKind::System
    } else if let Some(rest) = name.strip_prefix("com.apple.TimeMachine.") {
        if rest.ends_with(".backup") {
            SnapshotKind::TimeMachineBackup
        } else {
            SnapshotKind::TimeMachine
        }
    } else if name.starts_with("com.apple.os.update-") {
        SnapshotKind::Update
    } else {
        SnapshotKind::Other
    }
}

/// "com.apple.TimeMachine.2026-11-23-101530.local" -> "2026-11-23T10:15:30".
pub fn date_of(name: &str) -> Option<String> {
    let rest = name.strip_prefix("com.apple.TimeMachine.")?;
    let stamp = rest.split('.').next()?;
    let b = stamp.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|s| s.iter().all(u8::is_ascii_digit));
    if b.len() != 17 || !digits(0..4) || b[4] != b'-' || !digits(5..7) || b[7] != b'-' {
        return None;
    }
    if !digits(8..10) || b[10] != b'-' || !digits(11..17) {
        return None;
    }
    Some(format!(
        "{}T{}:{}:{}",
        &stamp[..10],
        &stamp[11..13],
        &stamp[13..15],
        &stamp[15..17]
    ))
}

/// Snapshots and purgeable space of the volume mounted at `mount`.
pub fn details(mount: &Path) -> SpaceDetails {
    #[cfg(target_os = "macos")]
    {
        SpaceDetails {
            purgeable: mac::purgeable(mount),
            snapshots: mac::snapshots(mount),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = mount;
        SpaceDetails::default()
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use plist::{Dictionary, Value};

    use super::{classify, date_of, Snapshot};
    use crate::volumes::apfs::{diskutil, volume_at};

    /// Reads the snapshot list `diskutil apfs listSnapshots -plist` prints.
    pub(super) fn parse(list: &Dictionary, booted: Option<&str>) -> Vec<(u64, Snapshot)> {
        let Some(items) = list.get("Snapshots").and_then(Value::as_array) else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(Value::as_dictionary)
            .filter_map(|s| {
                let name = s.get("SnapshotName")?.as_string()?.to_string();
                let xid = s
                    .get("SnapshotXID")
                    .and_then(Value::as_unsigned_integer)
                    .unwrap_or(0);
                let purgeable = s.get("Purgeable").and_then(Value::as_boolean) == Some(true);
                Some((
                    xid,
                    Snapshot {
                        kind: classify(&name, booted),
                        date: date_of(&name),
                        purgeable,
                        name,
                    },
                ))
            })
            .collect()
    }

    pub(super) fn snapshots(mount: &Path) -> Option<Vec<Snapshot>> {
        let info = diskutil(&["info", "-plist", mount.to_str()?])?;
        let booted = (info.get("APFSSnapshot").and_then(Value::as_boolean) == Some(true))
            .then(|| info.get("APFSSnapshotName").and_then(Value::as_string))
            .flatten()
            .map(str::to_string);
        let (dev, _) = volume_at(mount)?;
        let mut devices = vec![dev];
        // The startup disk is a system and a data volume; Time Machine and
        // most other snapshots of user data live on the data volume.
        if mount == Path::new("/") {
            if let Some((data, _)) = volume_at(Path::new("/System/Volumes/Data")) {
                devices.push(data);
            }
        }
        let mut all = Vec::new();
        let mut read_any = false;
        for dev in &devices {
            if let Some(list) = diskutil(&["apfs", "listSnapshots", "-plist", dev]) {
                read_any = true;
                all.extend(parse(&list, booted.as_deref()));
            }
        }
        if !read_any {
            return None;
        }
        all.sort_by_key(|(xid, _)| *xid);
        let mut seen = std::collections::HashSet::new();
        Some(
            all.into_iter()
                .map(|(_, s)| s)
                .filter(|s| seen.insert(s.name.clone()))
                .collect(),
        )
    }

    type CFTypeRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFURLVolumeAvailableCapacityKey: CFTypeRef;
        static kCFURLVolumeAvailableCapacityForImportantUsageKey: CFTypeRef;
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CFTypeRef,
            buffer: *const u8,
            len: isize,
            is_directory: u8,
        ) -> CFTypeRef;
        fn CFURLCopyResourcePropertyForKey(
            url: CFTypeRef,
            key: CFTypeRef,
            value: *mut CFTypeRef,
            error: *mut CFTypeRef,
        ) -> u8;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: CFTypeRef, the_type: isize, value: *mut c_void) -> u8;
        fn CFRelease(cf: CFTypeRef);
    }

    const K_CF_NUMBER_SINT64_TYPE: isize = 4;

    fn number_property(url: CFTypeRef, key: CFTypeRef) -> Option<i64> {
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: `url` and `key` are valid CF objects; the copied value is
        // released below.
        unsafe {
            if CFURLCopyResourcePropertyForKey(url, key, &mut value, std::ptr::null_mut()) == 0
                || value.is_null()
            {
                return None;
            }
            let mut out: i64 = 0;
            let ok = CFGetTypeID(value) == CFNumberGetTypeID()
                && CFNumberGetValue(
                    value,
                    K_CF_NUMBER_SINT64_TYPE,
                    &mut out as *mut i64 as *mut c_void,
                ) != 0;
            CFRelease(value);
            ok.then_some(out)
        }
    }

    /// Space macOS counts as available but has to free first: the gap
    /// between "available for important usage" and plain "available".
    pub(super) fn purgeable(mount: &Path) -> Option<u64> {
        let bytes = mount.as_os_str().as_bytes();
        // SAFETY: plain CoreFoundation calls; the URL is released before return.
        unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                bytes.as_ptr(),
                bytes.len() as isize,
                1,
            );
            if url.is_null() {
                return None;
            }
            let important = number_property(url, kCFURLVolumeAvailableCapacityForImportantUsageKey);
            let available = number_property(url, kCFURLVolumeAvailableCapacityKey);
            CFRelease(url);
            let (important, available) = (important?, available?);
            Some(important.saturating_sub(available).max(0) as u64)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::SnapshotKind;
        use super::*;

        const FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Snapshots</key>
	<array>
		<dict>
			<key>LimitingContainerShrink</key><false/>
			<key>Purgeable</key><true/>
			<key>SnapshotName</key><string>com.apple.TimeMachine.2026-11-23-101530.local</string>
			<key>SnapshotXID</key><integer>900</integer>
		</dict>
		<dict>
			<key>Purgeable</key><false/>
			<key>SnapshotName</key><string>com.apple.os.update-ABC123</string>
			<key>SnapshotXID</key><integer>500</integer>
		</dict>
		<dict>
			<key>Purgeable</key><false/>
			<key>SnapshotName</key><string>com.apple.os.update-MSUPrepareUpdate</string>
			<key>SnapshotXID</key><integer>700</integer>
		</dict>
		<dict>
			<key>SnapshotName</key><string>com.example.backup-tool.1</string>
		</dict>
	</array>
</dict>
</plist>"#;

        #[test]
        fn parses_diskutil_snapshot_list() {
            let dict = Value::from_reader(std::io::Cursor::new(FIXTURE))
                .unwrap()
                .into_dictionary()
                .unwrap();
            let list = parse(&dict, Some("com.apple.os.update-ABC123"));
            assert_eq!(list.len(), 4);
            let (xid, tm) = &list[0];
            assert_eq!(*xid, 900);
            assert_eq!(tm.kind, SnapshotKind::TimeMachine);
            assert!(tm.purgeable);
            assert_eq!(tm.date.as_deref(), Some("2026-11-23T10:15:30"));
            assert_eq!(list[1].1.kind, SnapshotKind::System);
            assert_eq!(list[2].1.kind, SnapshotKind::Update);
            assert!(!list[2].1.purgeable);
            assert_eq!(list[3].1.kind, SnapshotKind::Other);
            assert_eq!(list[3].0, 0);
        }

        #[test]
        fn reads_this_macs_startup_disk() {
            // The startup disk is APFS, so its snapshot list is readable (a
            // Mac normally runs from a sealed system snapshot, which then
            // shows up as the running system, never as extra space).
            let list = snapshots(Path::new("/")).expect("diskutil works");
            assert!(
                list.iter()
                    .filter(|s| s.kind == SnapshotKind::System)
                    .count()
                    <= 1
            );
            assert!(purgeable(Path::new("/")).is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_snapshot_names() {
        use SnapshotKind::*;
        let c = |n| classify(n, None);
        assert_eq!(
            c("com.apple.TimeMachine.2026-11-23-101530.local"),
            TimeMachine
        );
        assert_eq!(
            c("com.apple.TimeMachine.2026-11-23-101530.backup"),
            TimeMachineBackup
        );
        assert_eq!(c("com.apple.os.update-182F06D70C9D"), Update);
        assert_eq!(c("com.apple.os.update-MSUPrepareUpdate"), Update);
        assert_eq!(c("com.bombich.ccc.1234"), Other);
        assert_eq!(
            classify("com.apple.os.update-X", Some("com.apple.os.update-X")),
            System
        );
    }

    #[test]
    fn reads_time_machine_dates() {
        assert_eq!(
            date_of("com.apple.TimeMachine.2026-01-02-030405.local").as_deref(),
            Some("2026-01-02T03:04:05")
        );
        assert_eq!(date_of("com.apple.TimeMachine.2026-01-02.local"), None);
        assert_eq!(
            date_of("com.apple.TimeMachine.2026x01-02-030405.local"),
            None
        );
        assert_eq!(date_of("com.apple.os.update-ABC"), None);
    }

    #[test]
    fn other_systems_report_nothing() {
        if !cfg!(target_os = "macos") {
            let d = details(Path::new("/"));
            assert!(d.purgeable.is_none() && d.snapshots.is_none());
        }
    }
}
