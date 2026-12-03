# 2DriveScan – notes for Claude

Free, open source DaisyDisk alternative. Tauri 2 app: Rust backend, plain HTML/CSS/JS frontend (no bundler).
The owner communicates in Dutch; the app UI and repo docs are English (UI also has a Dutch translation).

## Layout
- `crates/scan-core` – parallel scanner (rayon) + arena tree (`Tree`, stable `NodeId`s). Pure Rust, unit tests.
  `listing.rs` reads folders (macOS: `getattrlistbulk`, cloud downloads disabled); `store.rs` saves/loads scans
  (LZ4, format v2 with file dates and excluded folders; v1 still loads); a rescan reuses folders whose mtime did
  not change (not when the previous scan lacks file dates or had other exclusions), and an interrupted scan is
  saved and continued. `Tree::compare_with` compares two scans by path; `duplicates.rs` finds identical files
  (size → first/last 16 KiB → XXH3 of the contents).
  `live.rs` keeps an open scan up to date: `Watcher` (live FSEvents stream), `Batcher` (debounce; the app's own
  folders are passive so saving cannot loop), and a refresh that patches the `Tree` in place (plan → read → apply,
  so the tree is only locked briefly; NodeIds stay, new nodes are appended, folders are added up again to the
  root). Clone ranges are cached in `Tree::extents` (not saved) so a refresh maps only new or changed clones.
  When the stream drops events, `live::recover` replays the stored history. Tests in `live_tests.rs`.
  macOS-only code is only tested on the macOS CI runner (`bulk_listing_matches_read_dir`).
- `src-tauri/src/main.rs` – Tauri commands (scan, view, list, search, trash, reveal, compare, duplicates…);
  `volumes.rs` – drive list and per-OS scan rules (stay on one volume, macOS firmlinks, Linux pseudo filesystems);
  `cleanup.rs` – cleanup suggestions per OS and the CSV export; `trashbin.rs` – measuring and emptying the Trash;
  `vmimages.rs` – disk images of container tools (OrbStack, Docker Desktop, Colima, Podman, Rancher Desktop): found
  by path, broken down by asking the tool's CLI (`docker system df -v`, `orbctl list/info`), cleanups. The
  breakdown is never stored in the tree: `get_view` / `list_children` add it as synthetic `part` nodes (id -1)
  below the image, scaled so they add up to the image's size as the tree has it, so saving, live refresh and
  Changes never see them. Breakdowns are cached per image path for a minute.
  Saving a new scan moves the finished one it replaces to `<hash>.prev` (the previous scan used for "Changes").
  `live.rs` – "Keep scan up to date" (macOS): one watcher session per open tree (stopped by `set_tree`), no
  refresh while a scan, duplicate search or trash runs, `scan-refreshed` / `live-status` events. A refreshed
  scan keeps its scan date (so saving it never rotates `.prev`), is saved at most every 2 minutes and on exit,
  and moves its history mark forward.
- `ui/js/main.js` – app controller; `sunburst.js` – canvas chart with camera-based zoom animation;
  `treemap.js` – squarified treemap with the same interface and colors;
  `mock.js` – demo backend used when `window.__TAURI__` is missing (browser preview / website demo);
  `i18n.js` – en + nl strings. Keep both languages in sync when adding strings.
  `settings.js` – settings dialog; `prefs.js` – preferences in localStorage (a new setting goes in `PREFS`,
  the dialog, and `applyPref` in main.js).

## Conventions
- Never delete the user's files permanently: removal always goes through the OS Trash (`trash` crate). The only
  files deleted directly are 2DriveScan's own saved scans (pruning beyond 12, "Remove saved scans" in Settings).
  One exception: "Empty Trash" (`src-tauri/src/trashbin.rs`, command `empty_trash`) empties the OS Trash, and only
  after the user clicked it and confirmed the dialog that shows the Trash's measured size. macOS: Finder via
  AppleScript (needs `NSAppleEventsUsageDescription` in `Info.plist` and the apple-events entitlement); Windows:
  `SHEmptyRecycleBinW`; Linux: `trash::os_limited::purge_all`. Nothing else may delete permanently, and tests must
  never empty the real Trash.
- Second exception (besides Empty Trash, the only place the app runs something that removes data): `vmimages.rs`
  runs a container tool's own CLI.
  Read-only to list what an image holds (`docker system df [-v] --format json`, `orbctl status`, `orbctl list`,
  `orbctl info <name>`), and four cleanups (`Action`: `docker volume prune -a`, `image prune -a`,
  `builder prune -a`, `container prune`), only after the user clicked Run and confirmed the dialog that lists what
  goes. Rules: the UI sends an action id, never a command line; arguments are fixed arrays, no shell; binaries come
  from a list of absolute paths and must be executable (missing: nothing runs); nothing runs unless the tool
  already runs, checked without starting it (socket connect; OrbStack also its control socket, then
  `orbctl status`), because the docker CLI on OrbStack's socket can start OrbStack; `DOCKER_HOST` points at the
  image's own engine; every command has a timeout and runs off the UI thread and outside the tree lock.
  Deleting a Linux machine (`orb delete`) is only shown to copy, never run. Tests use a fake `Runner`; never run a
  prune on a real machine in tests.
- New Tauri commands must be registered in `generate_handler!` and mirrored in `ui/js/mock.js`.
- Before pushing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- Commits are authored by the owner, with Claude as co-author. In a fresh checkout first run
  `git config user.name "Pierre Borckmans"` and `git config user.email "5610359+pierre-borckmans@users.noreply.github.com"`
  (GitHub's no-reply address, so no private email ends up in the public history), and end each message with a
  `Co-Authored-By: Claude …` line.
- UI check without a desktop: `npm run preview`, then screenshot with Playwright.

## Website (`website/`, 2drivescan.app)
- Laravel 13, no database, no build step. Texts in `website/lang/{en,nl}/site.php` (keep both in sync).
- The site shows downloads live from GitHub Releases, embeds `ui/` as a live demo, and renders
  `CHANGELOG.md` / `CHANGELOG.nl.md`. The server deploys `main` every 5 minutes (`website/deploy/2drivescan-deploy`,
  atomic releases with health check and rollback; layout in `website/README.md`).
- **Whenever the app changes, update the website in the same change:** feature texts in both languages,
  `docs/screenshots/` (re-render with Playwright), and both changelogs. Pushing to `main` deploys it.
- `/stats`: public download statistics from GitHub's download counters (`DownloadStats`), with a daily
  history written by `artisan downloads:snapshot` (hourly `2drivescan-downloads.timer` on the server).
- Tests: `cd website && php artisan test && ./vendor/bin/pint --test`.
- Server: CT 142 (192.168.1.145) in the owner's home network, nginx + PHP 8.4, published through a
  Cloudflare Tunnel (connector on CT 101). Not reachable from cloud sessions: server work goes through the
  owner's Remote Control session "Laravel omgeving 2DriveScan.app" on the Proxmox host (send_message).
  Changes to `website/deploy/2drivescan-deploy` must also be copied to `/usr/local/bin/` there.

## Releasing
1. `node scripts/bump-version.mjs X.Y.Z`, run `cargo update --workspace` (updates Cargo.lock), commit.
2. Push `main`, then start the release: `git tag vX.Y.Z && git push fork vX.Y.Z`, or (cloud sessions cannot
   push tags) `gh workflow run release.yml --ref main`, which creates the tag on publish.
   `.github/workflows/release.yml` builds macOS (universal dmg; ad-hoc signed unless the Apple secrets of docs/macos-signing.md are set),
   Windows (x64 msi/nsis, arm64 nsis), Linux (x64 + arm64 deb/rpm/AppImage) and publishes the release.
3. Add the release to `CHANGELOG.md` and `CHANGELOG.nl.md` before tagging; the website picks up the new
   installers automatically.
4. Auto-update: installed apps read `releases/latest/download/latest.json` from this fork
   (pierre-borckmans/2drivescan), which tauri-action uploads. Update packages are signed with the fork's updater
   key: the private key is `~/.tauri/2drivescan-fork.key` on the owner's Mac (password in the Keychain item
   "2DriveScan updater key password") and in the fork's secrets `TAURI_SIGNING_PRIVATE_KEY*`; the public key is
   in `tauri.conf.json`. Check the macOS job log says "Update packages will be signed". Never change the public
   key: existing installs would stop accepting updates.
