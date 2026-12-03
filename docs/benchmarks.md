# Scanner benchmarks

How fast the scanner reads a disk, where the time goes, and what was changed
to make it faster. Measured on an Apple Silicon Mac (16 cores: 12 performance,
4 efficiency; 64 GB) with macOS on its internal SSD (APFS).

## Results

Medians of interleaved runs of the scanner before this work (`66f241e`) and
after it, both built with the same benchmark program, on the same trees, with
a warm cache. Ranges are min to max.

| | Before | After | Change |
|---|---|---|---|
| Synthetic tree, fresh scan (7 runs each) | 3184 ms (3120-3250) | 1916 ms (1900-1987) | -40% |
| Synthetic tree, rescan (7 runs each) | 140 ms (135-142) | 122 ms (116-130) | -13% |
| Home folder, fresh scan (4 runs each) | 26.6 s (26.5-26.8) | 18.2 s (18.1-18.7) | -32% |
| Home folder, rescan (6 runs each) | 2730 ms (2659-2834) | 2617 ms (2452-2709) | -4% |
| Home folder, rescan with loading and freeing the previous scan | 3455 ms | 3090 ms | -11% |
| Loading the saved scan before a rescan (home, 5 runs) | 631 ms (626-648) | 379 ms (376-387) | -40% |
| Flattening the tree after the walk (home) | 203 ms | 45 ms | -78% |
| Peak memory, fresh scan (home) | 1493 MB | 1427 MB | -4% |
| Peak memory, fresh scan (synthetic) | 237 MB | 222 MB | -6% |
| CPU time, fresh scan (home, all threads, one profiled run each) | 309 s | 74 s | -76% |

The two trees:

- **Synthetic:** 1,000,000 files and 483 hard links in 133,980 folders (about
  7.5 files per folder, with a few folders of up to 1,200 files), 1.13M nodes.
  Made by `bench gen`, so anyone can rebuild it.
- **Home folder:** a real home folder with 5.7M files in 700k folders (6.4M
  nodes), read-only. It changes a little between runs (caches, mail), so its
  fingerprints differ from run to run; file and folder counts stay within
  0.1%.

The whole startup disk (`/`) was not measured separately: the home folder
holds most of its files, and a scan of `/` crosses into other volumes unless
the app's volume rules are applied, which the benchmark does not do.

"Fresh scan" is a scan without a previous scan. "Rescan" passes the previous
scan (`ScanOptions::previous`), as the app does; nearly all folders are
unchanged, so they are taken over after one `lstat` each. The rescan time is
the scan alone; loading the previous scan is listed separately (the app does
both before it shows the result).

## Warm and cold cache

All numbers are with a warm cache: the trees were scanned shortly before.
Cold numbers need `sudo purge`, which was not available. Scanning a disk image
right after attaching it (`hdiutil attach`) was tried as a stand-in, but it is
not cold either: the first and second scan of a 500k-file image took the same
time (3.7 s). The home folder is partly cold anyway: it has 700k folders and
the kernel keeps at most `kern.maxvnodes` = 263,168 vnodes here, so every
scan of it evicts and re-creates vnodes for most folders.

## Method

- `crates/scan-core/examples/bench.rs` runs each scan in a fresh process and
  prints the wall time, files/s, peak RSS (`getrusage`), node count, and a
  fingerprint of the whole tree (every path with its size, dates, kind and
  category, plus a check that children are sorted). Equal fingerprints mean
  the same tree. Options: `--rescan`, `--threads N`, `--post` (hidden space,
  first view, save, load), `--allocs` (counts heap allocations), `--raw`
  (the ceiling, below), `bench store <file>` (save and load only), and
  `bench gen <dir>` (the synthetic tree).
- `scripts/bench-ab.sh BASE CAND PATH ROUNDS` runs two builds alternately
  (AB, BA, AB, ...) and reports median, min and max of each.
- Profiles: `samply record --save-only --unstable-presymbolicate` on release
  builds with debug info, summed per function over all threads, weighted by
  CPU time.

### Other work on the machine

Three other agents were building, testing and running headless Chrome on the
same Mac during these measurements, and an endpoint security agent was active
(it sees every file system call). To limit the effect:

- `bench-ab.sh` waits before every run until no `cargo`, `rustc`,
  `clippy-driver` or headless Chrome process is running and all other
  processes together use less than 250% CPU (2.5 of 16 cores), checking every
  5 s for up to 5 minutes (`MAX_WAIT=300`). Their CPU use at the start of each run is logged;
  for the runs in the table it was 1.6 to 2.6 cores.
- Runs are interleaved, so remaining noise hits both builds alike.
- Gains under 5% were measured a second time before being kept.

One effect that interleaving also handles: the first scan of a tree after
scanning a different tree is slower (synthetic tree: 2.5 s instead of 1.9 s),
because the other tree's folders filled the vnode cache.

## Where the time goes

A fresh scan spends almost all of its time in three system calls. Share of CPU
time, all threads:

| | Synthetic before | Synthetic after | Home before | Home after |
|---|---|---|---|---|
| `getattrlistbulk` | 46.0% | 40.3% | 77.9% | 71.4% |
| `open` | 45.4% | 48.6% | 17.6% | 21.5% |
| `close` | 6.7% | 7.9% | 2.7% | 4.0% |
| Everything in user space | < 2% | < 3% | < 2% | < 3% |
| Total CPU time | 45.7 s | 15.5 s | 309 s | 74 s |

User space (parsing entries, allocations, building and flattening the tree,
categories, hard-link set, progress) is too small to matter for a fresh scan.
Allocations during a fresh scan of the synthetic tree: 2.33M before, 2.23M
after, about 2 per node.

**The ceiling.** `bench --raw` walks the same tree in parallel with the same
`getattrlistbulk` attributes and buffer, and does nothing else. At 8 threads
it took 1849 ms on the synthetic tree (scanner: 1896 ms) and 17.8 s on the
home folder (scanner: 18.0 s). The scanner is within 1 to 3% of what the
kernel allows; what is left to win is in how the kernel is called.

**Thread scaling.** The old default was 2 threads per core (32 here). Fresh
scan of the synthetic tree, 3 runs each, median:

| Threads | 1 | 2 | 4 | 6 | 8 | 12 | 16 | 24 | 32 |
|---|---|---|---|---|---|---|---|---|---|
| Scanner (ms) | 5507 | 3076 | 1786 | 1526 | 1896 | 2769 | 3003 | 3309 | 3346 |
| Raw listing (ms) | | | 1746 | | 1849 | | 3045 | | 3349 |

Home folder: 4 threads 29.7 s, 6: 20.7 s, 8: 18.0 s, 12: 17.6 s, 32: 28.2 s.

Past 6 to 12 threads the scan gets slower while the CPU time explodes:
system time for the synthetic tree was 5.2 s with 1 thread, 8.6 s with 6 and
42 s with 32, for the same work. That is lock contention inside the kernel
(the raw walk shows the same curve, so it is not the scanner). Which lock
cannot be seen without root (dtrace); vnode recycling and the endpoint
security agent are candidates. Fewer threads also cost less: a home scan
went from 309 s to 74 s of CPU time.

**Rescans** behave differently. They mostly call `lstat` on unchanged folders
(72% of their CPU time), which keeps scaling: home rescan with 4 threads
4.6 s, 8: 3.1 s, 12: 2.8 s, 16: 2.6 s, 32: 2.8 s.

**After the walk.** For the home folder (6.4M nodes): flattening the
temporary tree 45 ms, hidden space 0 ms, the first view 1 ms, saving 740 to
820 ms (LZ4 compression is more than half of it; the app saves after showing
the result), loading 379 ms, freeing the previous scan 90 ms.

## What was changed

1. **At most 8 folders read at once on macOS** (`scanner.rs`). Fresh scans
   use up to 8 threads. Rescans keep 2 threads per core, up to 32, because
   their `lstat` calls scale; a semaphore lets only 8 of them read folders at
   the same time. A rescan in which every folder changed took 3.1 s without
   the semaphore and 2.1 s with it (fresh scan: 1.9 s). Linux and Windows keep
   the old thread count; they were not measured.
2. **Parallel flattening** (`scanner.rs`). Each folder counts the nodes in
   its subtree, so every subtree gets its own slice of the arena and large
   ones are written in parallel. Nodes are now laid out in pre-order, the
   order saved scans already load in. 203 ms to 45 ms (home).
3. **Faster loading of saved scans** (`store.rs`). Records are parsed straight
   from the decompressor's buffer instead of byte by byte through it, names
   are allocated once instead of twice, and each folder's child list is sized
   from the stored count. 631 ms to 379 ms for 6.4M nodes, without more
   memory. The file format is unchanged.
4. **Capacity hints** (`listing.rs`, `scanner.rs`). Entry and file lists are
   sized up front instead of growing. 10% fewer allocations and 100 MB less
   peak memory for the home folder; no change in time.

## APFS clone information (0.6)

Counting clones once needs, per file, its clone flags, clone id and clone
reference count, and for clones that share only part of their blocks, the
private size (`ATTR_CMNEXT_*`, asked with `FSOPT_ATTR_CMN_EXTENDED`).
Measured on a synthetic tree of 215k files (`bench gen --files 200000` plus a
folder with a 64 MB image, 4 exact clones of it, 50 changed clones and a
`cp -c -R` copy of a 15k-file subtree), fresh scans, warm cache, 5 runs per
variant, interleaved:

| Attributes added to `getattrlistbulk` | Median |
|---|---|
| none | 509 ms |
| clone id + flags + reference count | 529 ms (noise: 479-559 ms over the runs) |
| private size alone | 751 ms |
| all four | 708 ms |

The private size makes the listing about 45% slower, so it is not asked in
bulk. A file that shares all its blocks has no private bytes; only files
that share part of their blocks (rare: changed clones) get one extra
`getattrlistat` call each. Before/after with `bench-ab.sh`, 9 rounds:

| | Before (`e2e`) | After | Change |
|---|---|---|---|
| Fresh scan | 462 ms (448-566) | 477 ms (463-515) | +3% |
| Rescan | 29 ms (27-30) | 28 ms (25-32) | none |
| Peak memory, fresh scan | 55 MB | 60 MB | +5 MB |

The trees differ by design (exact clones in one folder count once), so the
fingerprints differ.

On a real data volume (741 GB used, 6.8M files, scanned with `--one-volume`
and without Full Disk Access): the scanner used to count 965.5 GB. Exact
clones in the same folder took 1.1 GB off; 386.9 GB of the rest is shared
with clones. Of the overlap, 108.7 GB is exact clones in different folders
(630k clone groups, mostly worktrees). Most of the remainder was VM disk
images cloned from a golden image that grew afterwards: 221 changed clones
sharing 257.8 GB over 95 different lengths. Grouping changed clones only by
length found 19 GB of overlap; grouping by length or name finds 210 GB. The
total counted once is about 645 GB, between the private bytes alone
(577.5 GB, a hard lower bound) and the volume's used space.

## Mapping the blocks of changed clones

The estimate above can't see what changed clones really share: VM images
cloned from a golden image that was itself rebuilt from the previous
generation keep blocks of older generations. Since then the scanner asks, at
the end of a scan, where the blocks of those files are on the disk
(`fcntl(F_LOG2PHYS_EXT)`, holes skipped with `SEEK_DATA`/`SEEK_HOLE`) and
sweeps the physical ranges: a piece of disk used by k scanned files counts
k - 1 times. See `crates/scan-core/src/sharing.rs`.

Which files to map, measured on a saved scan of `/` with 627k groups of exact
clones and 227 changed clones (8 threads, first version without pieces):

| Mapped | Files opened | Time |
|---|---|---|
| Changed clones only | 227 | 4.0 s |
| + one file per exact group of 1 MiB or more | 1,632 | 4.1 s |
| + one file per exact group of 64 KiB or more | 16,354 | 8.7 s |
| + one file of every exact group | 627,051 | 58 s |

So changed clones are all mapped, and exact groups only from 1 MiB; smaller
exact groups still count once by clone id. One 84 GB disk image with 1.2M
extents takes 2.4 s on its own, so large files are mapped in 1 GiB pieces.
The kernel call does not scale with threads (same scan, all 2.8M extents):

| Threads | Time |
|---|---|
| 1 | 7.4 s |
| 4 | 3.2 to 3.9 s |
| 8 | 5.0 to 6.9 s |
| 16 | 17.7 s |

Mapping therefore runs on 4 threads of its own. A fresh scan of `/`
(`bench / --single --boot-volume`, 7.1M files, 2,342 pieces, load average
around 10 from other work) spent 3.4 s on it out of 77.6 s; mapping the saved
result again took 4.2 to 5.4 s (`bench clones`), sweep and working out every
folder's overlap included. The sets of files that share blocks are saved with
the scan, so loading needs no mapping: 1.13 s for 8.3M nodes.

On that scan (all files mapped, nothing estimated):

| | Bytes |
|---|---|
| Allocated, every clone counted | 1,339.0 GB |
| Overlap, estimate | 573.5 GB |
| Overlap, mapped | 558.9 GB |
| Counted once | 780.1 GB |
| Used on the container (all volumes) | 915.9 GB |

The estimate was 14.6 GB too high on this disk, not hundreds. The large hidden space
seen in the app came from a scan that read less: 6.9M files and 1,151.8 GB
allocated, against 7.1M files and 1,339.0 GB here.

## Fair shares

Sizes in the app split every shared piece of disk equally among the k files
that use it, so a folder's rows add up to the folder (`Tree::fair_size`).
The shares are worked out from the saved sharing sets whenever the overlap
is, so nothing new is saved. Same saved scan of `/` as above (8.3M nodes,
`bench store --runs 5`, two interleaved rounds per build, load average
around 9 from other work):

| | Before | After |
|---|---|---|
| Loading the saved scan | 1140 / 1145 ms | 1241 / 1255 ms |
| Removing the largest clone (works the overlap and shares out again) | 473 / 473 ms | 591 / 661 ms |

On that scan, all 1.24M folders add up exactly to their children and the
root equals the total counted once (789.1 GB). Adding up the categories of
the root takes 180 ms; what 20 large clones free together takes 400 ms (it
walks every file with clone information).

## Keeping a scan up to date (0.6)

With "Keep scan up to date" on, the app watches the scanned folder with an
FSEvents stream and, once changes settle, reads only the reported folders
and patches the open tree in place (`crates/scan-core/src/live.rs`). Measured
with `examples/live_bench.rs` on a test folder of 100,000 small files in
10,000 folders plus a 64 MB disk image with three clones (110,107 nodes),
two runs, warm cache. Other agents were working on the Mac (load average 3.4
to 6.4); no compiler was running when the runs started. Every refresh was
checked against a full scan of the folder afterwards: same sizes, file
counts, overlap and root fair share.

| Change | Folders read | Wall | CPU |
|---|---|---|---|
| Nothing (10 s, watcher on) | 0 | | 0.02 / 0.04 ms in 10 s |
| 1 GiB file created | 1 | 1.3 / 1.2 ms | 1.5 / 1.6 ms |
| 1 GiB file deleted | 1 | 2.0 / 0.4 ms | 2.6 / 0.6 ms |
| Folder of 10,000 files created | 1 (+ the new folder) | 15.3 / 14.2 ms | 16.1 / 15.7 ms |
| Folder of 10,000 files deleted | 2 / 2,219 | 1.1 / 91.6 ms | 1.4 / 148.2 ms |
| Exact clone of the image added | 2 | 2.7 / 0.3 ms | 2.7 / 0.6 ms |
| 4 MB of a clone rewritten | 1 | 3.0 / 0.9 ms | 4.8 / 1.4 ms |
| Clone deleted | 1 | 2.8 / 0.6 ms | 2.9 / 1.4 ms |
| Every folder checked ("Refresh" after lost events) | all | 37.6 / 59.0 ms | 126 / 189 ms |
| For comparison: rescan with the previous scan | all | 38.6 / 35.8 ms | 408 / 375 ms |

- **Idle.** The watcher thread sleeps in its run loop and the refresh thread
  waits on a condition variable: no timers, so no CPU while nothing changes.
  Watching `/` for 30 s while other agents built and ran tests delivered 825
  events for 123 folders and cost 8.3 ms of CPU (0.03% of one core) for
  receiving them; refreshes of those folders come on top.
- **Clones.** A new exact clone needs no mapping: the ranges of mapped files
  are kept in memory since the scan (`Tree::extents`, at most 4M ranges, 16
  bytes each) and exact clones share them. A rewritten clone maps that file
  and, when it was the one whose ranges stood for its group, one other member
  (2 files); a deleted clone maps 1. The full scan maps every clone again (3.4
  to 5.4 s on the disk measured above). Working the overlap and fair shares
  out again still walks every clone: 0.6 s on that disk (see "Fair shares"),
  and the tree is locked for writing meanwhile.
- **Dropped events.** Deleting the 10,000 files made macOS drop events for
  the stream in both runs (`MustScanSubDirs | UserDropped` on the root,
  repeated for about 3 s). In the first run the stored history still had
  every change (`history::folders_since`, 40 folders in 384 ms, the sync with
  the temp folder included), so only 2 folders were read. In the second the
  stored history had the drop too, and the benchmark checked every folder
  (2,219 read because their date changed or they were new since the scan,
  92 ms). The app does not do that by itself: it shows "Changes detected" with
  a Refresh link instead (see below). The exact-clone step of the second run
  also recovered its folders from the history (7 folders, 132 ms), after late
  drop events.

Why the refresh patches the tree instead of running a background rescan with
the open tree as `previous`: a rescan builds a second tree of the same size
next to the open one (a scan of the home folder peaks at 1.4 GB), copies
every node into it and maps every clone again (seconds on a full disk). The
rescan in the table also checks every folder's date; with the change history
it would skip that, but not the copy or the mapping. And the UI would have to
find its folder, selection and Collector again by path. Patching costs 1 to
16 ms here and keeps every NodeId, so the UI only fetches the view again.

Why "Changes detected" instead of an automatic full check when the stream
and the stored history both lost track: drops happen during bursts of disk
activity, which is when a full check (on a home folder: one `lstat` per
folder, 2.6 s and several CPU seconds) hurts most, and it can repeat while
the burst lasts. Most drops are recovered from the stored history without
the user noticing.

## Tried and dropped

| Idea | Result |
|---|---|
| Open subfolders with `openat` relative to the parent (raw walk) | 1 to 3% faster on the synthetic tree, slower on the home folder (19.6 s vs 17.8 s). Not worth holding parent folders open. |
| Ask for each folder's entry count (`ATTR_DIR_ENTRYCOUNT`) to skip empty folders and the final empty `getattrlistbulk` call | Wrong results: on the home folder the counts did not match what reading the folders returned (5.97M entries instead of 6.39M). |
| Fewer attributes per entry | No change on the synthetic tree; 9% faster on the home folder, but sizes, dates and inode numbers are needed. |
| `getattrlistbulk` buffer of 16 KiB, 64 KiB or 1 MiB instead of 256 KiB | No difference (home: 18.5, 18.5, 18.2 vs 18.3 s). |
| 32 threads with the 8-reader semaphore for fresh scans too | 6% slower than 8 threads (synthetic 2043 vs 1930 ms, home 19.4 vs 18.3 s). |
| 16 threads for rescans, no semaphore | No difference in a first A/B (3.84 vs 3.83 s); replaced by change 1. |
| Decompress the whole saved scan before parsing | As fast as the kept version (381 ms) but 311 MB more peak memory. |
| Read names without zeroing the buffer first | No difference (401 vs 395 ms). |

## Not done

- Rescans are bound by one `lstat` per unchanged folder. FSEvents-based
  rescans (separate work) avoid most of them.
- Saving takes 0.8 s for 6.4M nodes, mostly LZ4 compression; it happens after
  the result is shown, so it was left alone.
- Freeing the previous scan (90 ms) happens before the app reports the scan
  as done; it could move to a background thread in `main.rs`.
- No cold-cache numbers (see above) and no measurements on Linux or Windows.
- Every scan maps the clones again, rescans too (3 to 5 s on the disk above).
  Refreshes of an open scan reuse the extents of files whose date and length
  did not change; rescans could too if the extents were saved.
- Refreshes were not measured on a whole disk. Besides reading the changed
  folders, each one counts unreadable folders and the scan's statistics over
  every node, and a change to clones works the overlap out again (0.6 s).

## Reproducing

```sh
cargo build --release -p scan-core --example bench
B=target/release/examples/bench
$B gen /tmp/synth                       # 1M files, about 80 s
$B /tmp/synth --runs 5                  # fresh scans
$B /tmp/synth --runs 5 --rescan         # rescans
$B /tmp/synth --raw --threads 8         # the listing ceiling (macOS)
scripts/bench-ab.sh old-bench new-bench /tmp/synth 7 --post

# Keeping a scan up to date (macOS): test folder in the temp folder, about 30 s
cargo build --release -p scan-core --example live_bench
target/release/examples/live_bench --files 100000 --idle 10
target/release/examples/live_bench --watch / --idle 30   # events and CPU only
```

To compare two versions, build the example at each commit and copy the
binaries aside first: `bench-ab.sh` takes two binaries.
