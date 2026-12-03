# Changelog

All notable changes to 2DriveScan. The website shows this file on its changelog page;
the Dutch version lives in `CHANGELOG.nl.md`.

## Unreleased

- **Quicker rescans and opening, with every step shown.** Rescanning the open scan starts from it instead of
  loading the saved copy again (about 1.7 s less on a full disk), and the scan screen now says when it loads the
  previous scan, reads what changed and finishes up, instead of sitting at zero. Opening a saved scan shows a
  loading screen, and the volume details that come from `diskutil` are read while the scan loads.
- **See inside Docker's and OrbStack's disk images.** OrbStack, Docker Desktop, Colima, Podman and Rancher Desktop
  keep everything in one large disk image, which used to be a single block in the chart. When the tool is running,
  2DriveScan now asks it what is inside and the image opens like a folder: Docker volumes, images, containers,
  build cache and OrbStack's Linux machines, each with its size and whether anything uses it, plus "VM system &
  other" for the rest. The parts always add up to what the image takes on disk. A tool that is not running is never
  started: the image then says "Start OrbStack to see what is inside" (or that the tool is not installed).
  Unused volumes, unused images, build cache and stopped containers can be removed with a Run button. Like
  emptying the Trash, it first lists what goes and how much it frees, and runs the cleanup only on that image's
  own engine. Deleting a Linux machine is never done by the app: it shows the `orb delete` command to copy. The
  Docker cleanup suggestion no longer suggests `docker system prune`, which leaves volumes behind.
- **The open scan stays up to date (macOS).** While the app is open, it follows the changes macOS reports for the
  scanned folder. A few seconds after things settle, it reads only the folders that changed and updates the scan
  in the background: no rescan screen, and the folder you are in, the list and the Collector stay where they are.
  Sizes, the usage bar and hidden space follow, and clones keep counting once (only new or changed clones are
  measured again). A small "Up to date" / "Updating…" note sits in the status line. Nothing is updated while a scan,
  a duplicate search or a move to the Trash runs. If macOS loses track of changes and its change log cannot fill
  the gap, the status line says "Changes detected" with a Refresh link that checks every folder in the background.
  "Changes" keeps comparing with your last real scan; the updated scan is saved every few minutes and when you
  quit, so the next start begins from it. Switch it off in Settings → Scans → "Keep scan up to date".
- **Empty the Trash from the app.** Moving items to the Trash frees nothing until the Trash is emptied, so the
  Trash cleanup suggestion and the message after "Move to Trash" now have an "Empty Trash" button. It measures
  what the Trash holds on disk and asks "Permanently delete N items (size) in the Trash?" before it deletes
  anything. On a Mac, Finder empties the Trash (every drive and iCloud Drive), so the first time macOS asks whether
  2DriveScan may control Finder. On Windows the Recycle Bin of every drive is emptied, on Linux every trash folder.
  Afterwards the items leave the open scan, the scan is saved again and the free space is read again. The message
  after "Move to Trash" no longer says the space is freed: it says how much emptying the Trash will free.
- **APFS clones count once.** On a Mac, a copy made with `cp -c` or the Finder's Duplicate shares its blocks with
  the original, so five clones of a 12 GB disk image take 12 GB, not 60. 2DriveScan used to add them up anyway.
  Exact clones in one folder now count once (the one with the smallest name keeps the size, the others show
  "Clone of ..."). Clones spread over several folders, and clones that were changed afterwards, are subtracted
  from the scan total, the center of the chart and hidden space. Exact clones are grouped by their APFS clone id.
  For clones that were changed, 2DriveScan asks macOS where each file's blocks are on the disk and counts every
  block once, so VM images cloned from a golden image that was itself rebuilt from older generations add up
  correctly. This takes a few seconds at the end of a scan ("Measuring the space clones share"). Only files it
  cannot open fall back to an estimate by file length or name, marked with ~. Blocks that several files share are
  split equally among them: three VM images cloned from a 12 GB golden image each take 4 GB of it. So the rows of a
  folder always add up to the folder, percentages add up to 100% and the chart slices match the numbers, up to the
  scan total. This size is used everywhere: list rows, the chart, search results, File types, Changes, the Collector
  and the CSV export. The tooltip gives an item's fair share, what moving it to the Trash frees, and its size with
  shared blocks counted in full. The usage tooltip lists how much was counted more than once.
  Tooltips, list rows, the Collector and the Trash confirmation say how much moving an item to the Trash really
  frees. Collect several clones of one image and the Collector counts the blocks only they use as freed, once.
  Duplicates no longer lists clones that share all their space, and the CSV export has two new columns at the end,
  "Frees (bytes)" and "Full size (bytes)".
- **Much faster rescans on macOS.** macOS keeps a log of which folders change (FSEvents). A rescan now asks it
  what changed since the last scan, reads only those folders and takes the rest over without touching the disk.
  The status bar says so ("updated 120 changed folders in 0.4 s"). When the log can't be trusted (events were
  dropped, the volume's log was reset, the last scan is more than 30 days old), 2DriveScan checks every folder
  as before. A file that grows inside an unchanged folder is now picked up too.
- **Hidden space, broken down.** On macOS, the other volumes on the same disk (Preboot, Recovery, VM, Update, or
  volumes you added yourself, such as a Nix store) now get their own slice with their name and size, and a tooltip
  says what each one is for. Only what is left over is still called hidden space. The usage bar at the top shows
  hidden space as a hatched piece too; hover it for the breakdown.
- **Snapshots and purgeable space.** On a Mac, the usage bar now shows purgeable space: free space macOS first has to
  clear (purgeable snapshots, caches, files also stored in iCloud). Click the bar or the hidden space slice to see
  the local APFS snapshots of the disk, grouped as Time Machine, macOS update or other apps, with what to do about
  each: a Terminal command to copy for Time Machine, a button to Software Update for a pending update. macOS does
  not report how much space a single snapshot takes, so 2DriveScan shows none, and it never deletes snapshots
  itself.
- **Full Disk Access check.** 2DriveScan now checks whether it has Full Disk Access. With access on, the status bar
  no longer asks for it when only macOS system folders (readable by no app) are left unread, and Settings shows
  whether access is on.
- **Protected folders.** System folders (`/System`, `/usr`, `/private`, `C:\Windows`, ...) and key folders such as
  the home folder, `~/Library`, Applications and Downloads are locked: they show a small lock and cannot be added to
  the Collector or moved to the Trash. Inside the folders that are only locked themselves (Library, Downloads, ...)
  everything can still be removed, so cleanup suggestions keep working.
- **Developer cleanup.** The **Clean up** tab has a Developer tools group with more places: Rust `target` folders
  (only next to a `Cargo.toml`), Python virtual environments (`.venv`/`venv` with a `pyvenv.cfg`), `__pycache__`,
  Xcode device support files, and the caches of Bun, Maven, VS Code, Hugging Face and LM Studio models. Space that
  a tool manages itself is never moved to the Trash. For Docker's disk image, the Nix store, simulator devices,
  Homebrew, pnpm, uv, Go, rustup, Ollama and the Android SDK the tab shows the size and the command that frees it,
  with a **Copy command** button. 2DriveScan never runs these commands itself.

## 0.5.0 – 2026-11-08

- **What changed since the last scan.** 2DriveScan keeps the previous scan of each drive or folder and compares:
  the new **Changes** tab lists what grew, shrank or is new, and **Changes** colors the chart by it (red grew,
  turquoise shrank, pink new). Tooltips show the change too.
- **Duplicate files.** The **Duplicates** tab finds files with exactly the same contents below the open folder,
  comparing sizes, then the start and end, then the whole contents. Renamed copies are found as well; hard links
  are not counted as copies. Collect the extra copies of one group or all groups; the original stays.
- **Cleanup suggestions.** The **Clean up** tab lists places where space piles up: app caches, logs, Xcode build
  data and archives, simulator caches, iPhone and iPad backups, npm/Gradle/Cargo caches, `node_modules` folders,
  downloads not changed in 3 months, and the Trash. Add one to the Collector in a click; nothing is removed
  without your confirmation.
- **Treemap.** Switch the chart between the sunburst and a treemap (nested boxes), next to the color buttons or
  in Settings.
- **Age filter.** Largest files can be limited to files not changed in 3 months, 6 months, 1 or 2 years, and show
  when each file last changed.
- **Exclude folders.** Right-click a folder and choose **Exclude from scans**, or manage the list in Settings ›
  Scans. On a whole drive, excluded space counts as hidden space.
- **Export as CSV.** The new button next to the folder name saves its folders (and files of 1 MB or more) with
  sizes and dates as a CSV file.

Saved scans now include file dates, so the first scan after updating reads everything once.

## 0.4.0 – 2026-11-04

- **Settings.** A new settings window (the gear in the title bar, or Ctrl/⌘ + ,) with:
  - **Updates:** see which version you have, check for a new one, install it with one click, and switch the
    check at startup on or off.
  - **Theme** (system, light, dark) and **language** (system, English, Nederlands), applied right away.
  - **Sizes** in 1000- or 1024-based units, or automatic like your system.
  - **Chart:** color by folders or file types (remembered), 4 to 7 folder levels, and animations on or off.
  - **Saved scans:** see how much space they take and remove them.
  - **About:** links to the website, GitHub, the changelog and the bug and feature forms, and the keyboard
    shortcuts.
- The gear shows a dot when a new version is available.
- Fixed: primary buttons lost their color when you hovered over them, which made the text hard to read in
  light mode.

## 0.3.0 – 2026-11-04

- **Automatic updates.** 2DriveScan checks for a new version when it starts and installs it with one click
  ("Install and restart"), with a progress bar. Updates are signed; anything without a valid signature is
  refused. Works for every installer: macOS, Windows (setup.exe and .msi) and Linux (.deb, .rpm, AppImage).
- The start screen has **Check for updates** and a switch to turn the automatic check off.
- No updates are installed while a scan is running.

This version has to be installed by hand once; after that, 2DriveScan updates itself.

## 0.2.1 – 2026-11-03

- Fixed: a finished scan was saved as "unfinished" when some folders could not be read (normal on macOS
  without Full Disk Access), so the app returned to the start screen instead of showing the result. Use
  **Continue scan** once to finish it; the progress you already have is kept.

## 0.2.0 – 2026-11-03

Much faster scans, and you no longer have to start from zero.

- **Cloud files are no longer downloaded.** On macOS, scanning iCloud Drive and other cloud folders made the
  system download everything that was only in the cloud, which could make a scan take half an hour. Those
  folders are now skipped; files that are not downloaded take no disk space anyway.
- **Faster macOS scanner** that reads names, sizes and dates of many files per system call (`getattrlistbulk`).
- **Scans are saved.** The start screen shows when each drive was last scanned; open the result instantly.
- **Quick rescans.** A rescan only reads the folders that changed since the last scan and takes over the rest,
  usually seconds instead of minutes. Hold Alt/Option while clicking Rescan for a full scan.
- **Interrupted scans continue.** Cancel a scan or quit the app, and the next scan picks up where it stopped.

## 0.1.1 – 2026-11-03

- The macOS app is now signed with a Developer ID certificate and notarized by Apple, so it opens
  without security warnings.

## 0.1.0 – 2026-11-03

The first public release.

- **Interactive sunburst** of any drive or folder, with smooth animated zooming.
- **Fast parallel scanner** written in Rust that counts real on-disk sizes and handles hard links.
- **Hidden space**: used space that no file accounts for is shown as its own segment.
- **Side panel** with folder contents, the largest files, a file type breakdown and search.
- **Color by folder or by file type.**
- **Collector**: drag items in and move them to the Trash or Recycle Bin in one go.
- Light and dark mode, English and Dutch.
- Installers for macOS (universal), Windows (x64, ARM64) and Linux (deb, rpm, AppImage for x64 and ARM64).
