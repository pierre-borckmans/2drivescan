//! Cleanup suggestions: well-known places where space piles up (caches,
//! build output, old phone backups, the Trash, old downloads, developer
//! tools).
//!
//! Suggestions come from the scan that is open; nothing extra is read from
//! disk. They are only suggestions: the user reviews them in the Collector,
//! and anything removed goes to the Trash. Space that a tool manages itself
//! (the Nix store, simulators) is never trashed: those suggestions show the
//! command that frees it, for the user to run. Disk images of container and
//! VM tools (Docker Desktop, OrbStack, ...) come from `vmimages`, which can
//! tell what is inside and offers its own cleanups.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use scan_core::{Kind, Node, NodeId, Tree};
use serde::Serialize;

/// Suggestions smaller than this are not worth showing.
const MIN_SIZE: u64 = 20 * 1024 * 1024;
/// Most items handed to the Collector for one suggestion.
const MAX_ITEMS: usize = 5000;
/// Downloads not modified for this long count as old.
const OLD_DOWNLOAD_DAYS: u64 = 90;

#[derive(Clone, Copy)]
enum Rule {
    /// Everything inside the folder can go; the folder itself stays.
    Contents,
    /// Shown for information only: the size of the file or folder (the Trash:
    /// the UI offers to empty it; with a command: a tool frees it).
    Info,
    /// Every outermost folder with this name below the scan root.
    Named(&'static str),
    /// Every outermost folder with this name that has a file with the second
    /// name next to it (Cargo's `target` next to `Cargo.toml`).
    NextTo(&'static str, &'static str),
    /// Every outermost folder with one of these names that holds a file with
    /// the second name (a Python virtual environment holds `pyvenv.cfg`).
    Holding(&'static [&'static str], &'static str),
    /// Files in the folder (and below) not modified for a while.
    OldFiles(u64),
    /// Another volume on the same disk (APFS), counted in the hidden space of
    /// a scan of the startup disk.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Volume(&'static str),
}

struct Place {
    key: &'static str,
    /// Relative to the home folder, or absolute when starting with `/` or a drive.
    path: &'static str,
    rule: Rule,
    /// Command that frees the space (the app never runs it).
    command: Option<&'static str>,
    /// Belongs to developer tools (shown in its own group).
    dev: bool,
}

const fn place(key: &'static str, path: &'static str, rule: Rule) -> Place {
    Place {
        key,
        path,
        rule,
        command: None,
        dev: false,
    }
}

/// Developer files that can go to the Trash.
const fn dev(key: &'static str, path: &'static str, rule: Rule) -> Place {
    Place {
        key,
        path,
        rule,
        command: None,
        dev: true,
    }
}

/// Space a developer tool manages: shown with the command that frees it.
const fn tool(key: &'static str, path: &'static str, command: &'static str) -> Place {
    Place {
        key,
        path,
        rule: Rule::Info,
        command: Some(command),
        dev: true,
    }
}

const PYTHON_VENV: Rule = Rule::Holding(&[".venv", "venv"], "pyvenv.cfg");
const CARGO_TARGET: Rule = Rule::NextTo("target", "Cargo.toml");
/// Docker's data in a folder (Linux without a VM): shows what takes the
/// space. `docker system prune` would leave volumes, which are often most of
/// it, so the app does not suggest it.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const DOCKER_DF: &str = "docker system df -v";
#[cfg(not(windows))]
const NIX_GC: &str = "nix-collect-garbage -d";

#[cfg(target_os = "macos")]
const PLACES: &[Place] = &[
    place("caches", "Library/Caches", Rule::Contents),
    place("logs", "Library/Logs", Rule::Contents),
    place(
        "ios_backups",
        "Library/Application Support/MobileSync/Backup",
        Rule::Contents,
    ),
    place(
        "old_downloads",
        "Downloads",
        Rule::OldFiles(OLD_DOWNLOAD_DAYS),
    ),
    place("trash", ".Trash", Rule::Info),
    dev(
        "xcode_derived",
        "Library/Developer/Xcode/DerivedData",
        Rule::Contents,
    ),
    dev(
        "xcode_archives",
        "Library/Developer/Xcode/Archives",
        Rule::Contents,
    ),
    dev(
        "device_support",
        "Library/Developer/Xcode/iOS DeviceSupport",
        Rule::Contents,
    ),
    dev(
        "device_support_watch",
        "Library/Developer/Xcode/watchOS DeviceSupport",
        Rule::Contents,
    ),
    dev(
        "device_support_tv",
        "Library/Developer/Xcode/tvOS DeviceSupport",
        Rule::Contents,
    ),
    dev(
        "simulator_caches",
        "Library/Developer/CoreSimulator/Caches",
        Rule::Contents,
    ),
    tool(
        "simulators",
        "Library/Developer/CoreSimulator/Devices",
        "xcrun simctl delete unavailable",
    ),
    Place {
        key: "nix_store",
        path: "",
        rule: Rule::Volume("Nix Store"),
        command: Some(NIX_GC),
        dev: true,
    },
    tool("nix_store", "/nix/store", NIX_GC),
    tool(
        "homebrew",
        "Library/Caches/Homebrew",
        "brew cleanup --prune=all",
    ),
    tool("pnpm_store", "Library/pnpm/store", "pnpm store prune"),
    tool("uv_cache", ".cache/uv", "uv cache clean"),
    tool("go_build", "Library/Caches/go-build", "go clean -cache"),
    tool("go_modules", "go/pkg/mod", "go clean -modcache"),
    tool("rustup", ".rustup/toolchains", "rustup toolchain list"),
    tool("ollama", ".ollama/models", "ollama list"),
    tool(
        "android_images",
        "Library/Android/sdk/system-images",
        "sdkmanager --list_installed",
    ),
    tool("android_avd", ".android/avd", "avdmanager list avd"),
    dev("npm_cache", ".npm/_cacache", Rule::Contents),
    dev("bun_cache", ".bun/install/cache", Rule::Contents),
    dev("gradle_cache", ".gradle/caches", Rule::Contents),
    dev("maven_repo", ".m2/repository", Rule::Contents),
    dev("cargo_cache", ".cargo/registry/cache", Rule::Contents),
    dev("huggingface", ".cache/huggingface", Rule::Contents),
    dev("lm_studio", ".lmstudio/models", Rule::Contents),
    dev("lm_studio", ".cache/lm-studio/models", Rule::Contents),
    dev(
        "vscode_cache",
        "Library/Application Support/Code/CachedData",
        Rule::Contents,
    ),
    dev("node_modules", "", Rule::Named("node_modules")),
    dev("cargo_target", "", CARGO_TARGET),
    dev("python_venv", "", PYTHON_VENV),
    dev("pycache", "", Rule::Named("__pycache__")),
];

#[cfg(target_os = "windows")]
const PLACES: &[Place] = &[
    place("temp", "AppData/Local/Temp", Rule::Contents),
    place("crash_dumps", "AppData/Local/CrashDumps", Rule::Contents),
    place(
        "old_downloads",
        "Downloads",
        Rule::OldFiles(OLD_DOWNLOAD_DAYS),
    ),
    place("trash", "C:/$Recycle.Bin", Rule::Info),
    tool("pnpm_store", "AppData/Local/pnpm/store", "pnpm store prune"),
    tool("uv_cache", "AppData/Local/uv/cache", "uv cache clean"),
    tool("go_build", "AppData/Local/go-build", "go clean -cache"),
    tool("go_modules", "go/pkg/mod", "go clean -modcache"),
    tool("rustup", ".rustup/toolchains", "rustup toolchain list"),
    tool("ollama", ".ollama/models", "ollama list"),
    tool(
        "android_images",
        "AppData/Local/Android/Sdk/system-images",
        "sdkmanager --list_installed",
    ),
    tool("android_avd", ".android/avd", "avdmanager list avd"),
    dev("npm_cache", "AppData/Local/npm-cache", Rule::Contents),
    dev("yarn_cache", "AppData/Local/Yarn/Cache", Rule::Contents),
    dev("pip_cache", "AppData/Local/pip/Cache", Rule::Contents),
    dev("bun_cache", ".bun/install/cache", Rule::Contents),
    dev("gradle_cache", ".gradle/caches", Rule::Contents),
    dev("maven_repo", ".m2/repository", Rule::Contents),
    dev("cargo_cache", ".cargo/registry/cache", Rule::Contents),
    dev("jetbrains_cache", "AppData/Local/JetBrains", Rule::Contents),
    dev("huggingface", ".cache/huggingface", Rule::Contents),
    dev("lm_studio", ".lmstudio/models", Rule::Contents),
    dev("lm_studio", ".cache/lm-studio/models", Rule::Contents),
    dev(
        "vscode_cache",
        "AppData/Roaming/Code/CachedData",
        Rule::Contents,
    ),
    dev("node_modules", "", Rule::Named("node_modules")),
    dev("cargo_target", "", CARGO_TARGET),
    dev("python_venv", "", PYTHON_VENV),
    dev("pycache", "", Rule::Named("__pycache__")),
];

/// Linux and other Unix systems. Caches below `~/.cache` (pip, yarn,
/// JetBrains, Hugging Face, go-build) are part of the first suggestion.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const PLACES: &[Place] = &[
    place("caches", ".cache", Rule::Contents),
    place(
        "old_downloads",
        "Downloads",
        Rule::OldFiles(OLD_DOWNLOAD_DAYS),
    ),
    place("trash", ".local/share/Trash", Rule::Info),
    tool("docker", "/var/lib/docker", DOCKER_DF),
    tool("nix_store", "/nix/store", NIX_GC),
    tool("homebrew", ".cache/Homebrew", "brew cleanup --prune=all"),
    tool("pnpm_store", ".local/share/pnpm/store", "pnpm store prune"),
    tool("uv_cache", ".cache/uv", "uv cache clean"),
    tool("go_build", ".cache/go-build", "go clean -cache"),
    tool("go_modules", "go/pkg/mod", "go clean -modcache"),
    tool("rustup", ".rustup/toolchains", "rustup toolchain list"),
    tool("ollama", ".ollama/models", "ollama list"),
    tool(
        "android_images",
        "Android/Sdk/system-images",
        "sdkmanager --list_installed",
    ),
    tool("android_avd", ".android/avd", "avdmanager list avd"),
    dev("npm_cache", ".npm/_cacache", Rule::Contents),
    dev("bun_cache", ".bun/install/cache", Rule::Contents),
    dev("gradle_cache", ".gradle/caches", Rule::Contents),
    dev("maven_repo", ".m2/repository", Rule::Contents),
    dev("cargo_cache", ".cargo/registry/cache", Rule::Contents),
    dev("lm_studio", ".lmstudio/models", Rule::Contents),
    dev("vscode_cache", ".config/Code/CachedData", Rule::Contents),
    dev("node_modules", "", Rule::Named("node_modules")),
    dev("cargo_target", "", CARGO_TARGET),
    dev("python_venv", "", PYTHON_VENV),
    dev("pycache", "", Rule::Named("__pycache__")),
];

#[derive(Serialize)]
pub struct Suggestion {
    /// Identifies the text shown for it (translated in the UI).
    pub key: &'static str,
    /// Folder to open when the suggestion is clicked, if there is one.
    pub focus: Option<NodeId>,
    pub path: Option<String>,
    pub size: u64,
    /// About how much removing it frees, when that is less than `size`
    /// (blocks shared with APFS clones elsewhere stay on disk).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reclaimable: Option<u64>,
    /// Number of items the suggestion covers.
    pub count: usize,
    /// Items to put in the Collector (empty for information-only suggestions).
    pub ids: Vec<NodeId>,
    /// More items exist than were put in `ids`.
    pub truncated: bool,
    /// Only information: nothing to collect (the Trash, tool-managed space).
    pub info: bool,
    /// The items are folders found anywhere in the scan (`node_modules`, ...).
    pub folders: bool,
    /// Command the user can run to free the space.
    pub command: Option<&'static str>,
    /// Belongs to developer tools.
    pub dev: bool,
    /// A disk image of a container or VM tool (key `vm_image`): which tool.
    /// `focus` is the image itself; the UI shows what is inside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<crate::vmimages::Tool>,
}

fn resolve(home: Option<&Path>, path: &str) -> Option<PathBuf> {
    let p = Path::new(path);
    if p.is_absolute() || path.get(1..2) == Some(":") {
        Some(p.to_path_buf())
    } else {
        Some(home?.join(p))
    }
}

/// Folders below the root are not searched when they hold installed packages
/// or version history: matches in there belong to something else.
fn skipped(tree: &Tree, node: &Node) -> bool {
    matches!(&*node.name, "node_modules" | ".git") || holds(tree, node, "pyvenv.cfg")
}

/// `node` has a direct child (not a folder) called `name`.
fn holds(tree: &Tree, node: &Node, name: &str) -> bool {
    node.children.iter().any(|&c| {
        tree.get(c)
            .is_some_and(|n| n.kind != Kind::Dir && &*n.name == name)
    })
}

/// Outermost folders below the root for which `matches` is true, largest
/// first. Matches are not searched further.
fn outermost(tree: &Tree, matches: impl Fn(&Node) -> bool) -> Vec<NodeId> {
    let mut out = Vec::new();
    let Some(root) = tree.get(tree.root()) else {
        return out;
    };
    let mut stack: Vec<NodeId> = root.children.clone();
    while let Some(c) = stack.pop() {
        let Some(n) = tree.get(c) else { continue };
        if n.kind != Kind::Dir {
            continue;
        }
        if matches(n) {
            out.push(c);
        } else if !skipped(tree, n) {
            stack.extend_from_slice(&n.children);
        }
    }
    out.sort_by_key(|&d| std::cmp::Reverse(tree.get(d).map_or(0, |n| n.size)));
    out
}

/// Suggestions for the scan that is open, largest first.
pub fn suggestions(tree: &Tree, home: Option<&Path>) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = Vec::new();
    for place in PLACES {
        let base = |focus, path, size, count| Suggestion {
            key: place.key,
            focus,
            path,
            size,
            reclaimable: None,
            count,
            ids: Vec::new(),
            truncated: false,
            info: true,
            folders: false,
            command: place.command,
            dev: place.dev,
            tool: None,
        };
        let suggestion = match place.rule {
            Rule::Named(_) | Rule::NextTo(..) | Rule::Holding(..) => {
                let dirs = outermost(tree, |n| match place.rule {
                    Rule::Named(name) => &*n.name == name,
                    Rule::NextTo(name, sibling) => {
                        &*n.name == name
                            && tree.get(n.parent).is_some_and(|p| holds(tree, p, sibling))
                    }
                    Rule::Holding(names, file) => names.contains(&&*n.name) && holds(tree, n, file),
                    _ => false,
                });
                let size = dirs.iter().map(|&d| tree.fair_size(d)).sum();
                Some(Suggestion {
                    info: false,
                    folders: true,
                    truncated: dirs.len() > MAX_ITEMS,
                    ids: dirs.iter().copied().take(MAX_ITEMS).collect(),
                    ..base(None, None, size, dirs.len())
                })
            }
            Rule::Volume(name) => tree.get(tree.root()).and_then(|root| {
                root.children
                    .iter()
                    .filter_map(|&c| tree.get(c))
                    .find(|n| n.kind == Kind::Hidden && &*n.name == name)
                    .map(|n| base(None, None, n.size, 1))
            }),
            rule => {
                let Some(path) = resolve(home, place.path) else {
                    continue;
                };
                let Some(id) = tree.find_path(&path) else {
                    continue;
                };
                let Some(node) = tree.get(id) else { continue };
                let shown = Some(path.display().to_string());
                match rule {
                    // A single file, such as Docker's disk image: show the
                    // folder it is in.
                    Rule::Info if node.kind != Kind::Dir => {
                        base(Some(node.parent), shown, tree.fair_size(id), 1).into()
                    }
                    _ if node.kind != Kind::Dir => continue,
                    Rule::Info => {
                        base(Some(id), shown, tree.fair_size(id), node.children.len()).into()
                    }
                    Rule::Contents => {
                        let kids: Vec<NodeId> = node.children.clone();
                        Some(Suggestion {
                            info: false,
                            truncated: kids.len() > MAX_ITEMS,
                            ids: kids.iter().copied().take(MAX_ITEMS).collect(),
                            ..base(Some(id), shown, tree.fair_size(id), kids.len())
                        })
                    }
                    Rule::OldFiles(days) => {
                        if !tree.has_file_dates() {
                            continue;
                        }
                        let cutoff = SystemTime::now()
                            .checked_sub(Duration::from_secs(days * 86_400))
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map_or(0, |d| d.as_nanos() as i64);
                        let mut files: Vec<(u64, NodeId)> = Vec::new();
                        tree.for_each_descendant(id, |cid, n| {
                            if n.kind != Kind::Dir
                                && n.kind != Kind::Hidden
                                && n.mtime != 0
                                && n.mtime < cutoff
                            {
                                files.push((tree.fair_size(cid), cid));
                            }
                        });
                        files.sort_by_key(|&(size, _)| std::cmp::Reverse(size));
                        Some(Suggestion {
                            info: false,
                            truncated: files.len() > MAX_ITEMS,
                            ids: files.iter().take(MAX_ITEMS).map(|&(_, id)| id).collect(),
                            ..base(
                                Some(id),
                                shown,
                                files.iter().map(|&(s, _)| s).sum(),
                                files.len(),
                            )
                        })
                    }
                    Rule::Named(_) | Rule::NextTo(..) | Rule::Holding(..) | Rule::Volume(_) => {
                        unreachable!()
                    }
                }
            }
        };
        let Some(mut s) = suggestion.filter(|s| s.size >= MIN_SIZE && s.count > 0) else {
            continue;
        };
        s.reclaimable = reclaimable(tree, &s).filter(|&r| r < s.size);
        // The same tool can live in two places (LM Studio); keep the larger.
        if let Some(prev) = out.iter_mut().find(|p| p.key == s.key) {
            if s.size > prev.size {
                *prev = s;
            }
            continue;
        }
        out.push(s);
    }
    if let Some(home) = home {
        let specs = crate::vmimages::specs(home);
        for (id, spec) in crate::vmimages::find_in_tree(tree, &specs) {
            let size = tree.fair_size(id);
            if size < MIN_SIZE {
                continue;
            }
            out.push(Suggestion {
                key: "vm_image",
                focus: Some(id),
                path: Some(tree.path_of(id).display().to_string()),
                size,
                reclaimable: None,
                count: 1,
                ids: Vec::new(),
                truncated: false,
                info: true,
                folders: false,
                command: None,
                dev: true,
                tool: Some(spec.tool),
            });
        }
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out
}

/// What removing a suggestion's items frees, as far as the scan knows.
fn reclaimable(tree: &Tree, s: &Suggestion) -> Option<u64> {
    if !s.ids.is_empty() {
        let size: u64 = s.ids.iter().map(|&id| tree.fair_size(id)).sum();
        // Clones that share blocks only with each other count once.
        let frees = tree.reclaimable_together(&s.ids);
        // Items beyond the ones listed count fully.
        return Some(frees + s.size.saturating_sub(size));
    }
    let id = tree.find_path(Path::new(s.path.as_deref()?))?;
    Some(tree.reclaimable(id))
}

// ------------------------------------------------------------------ CSV export

/// Files at least this big get their own row; folders always do.
pub const CSV_MIN_FILE: u64 = 1_000_000;
const CSV_MAX_ROWS: usize = 1_000_000;

/// Writes the folders (and files of at least [`CSV_MIN_FILE`] bytes) below
/// `id` as CSV, parents before their children, largest first. Returns the
/// number of rows.
pub fn write_csv(tree: &Tree, id: NodeId, out: &mut impl std::io::Write) -> std::io::Result<usize> {
    // UTF-8 byte order mark: spreadsheet apps then read names correctly.
    // New columns go at the end, so existing spreadsheets keep working.
    out.write_all(
        "\u{feff}Path,Type,Size (bytes),Size,Items,Modified,Frees (bytes),Full size (bytes)\n"
            .as_bytes(),
    )?;
    let mut rows = 0;
    let mut stack: Vec<(NodeId, String)> = vec![(id, tree.path_of(id).display().to_string())];
    let sep = std::path::MAIN_SEPARATOR;
    while let Some((cur, path)) = stack.pop() {
        let Some(n) = tree.get(cur) else { continue };
        let kind = scan_core::kind_str(n.kind);
        let kind = if kind == "dir" { "folder" } else { kind };
        let modified = if n.kind == Kind::Dir {
            String::new()
        } else {
            date(n.mtime)
        };
        // As in the app: blocks that APFS clones share are split fairly
        // among the files that use them (see `Tree::fair_size`).
        let size = tree.fair_size(cur);
        // What moving it to the Trash frees: less than its size for APFS
        // clones that share blocks with files elsewhere.
        let frees = if n.kind == Kind::Hidden {
            String::new()
        } else {
            tree.reclaimable(cur).to_string()
        };
        // With every clone's blocks counted in full.
        let full = if n.kind == Kind::Hidden {
            String::new()
        } else {
            tree.full_size(cur).to_string()
        };
        writeln!(
            out,
            "{},{},{},{},{},{},{},{}",
            quote(&path),
            kind,
            size,
            human(size),
            n.items,
            modified,
            frees,
            full
        )?;
        rows += 1;
        if rows >= CSV_MAX_ROWS {
            break;
        }
        // Reverse, so the largest child comes off the stack first.
        for &c in n.children.iter().rev() {
            let Some(child) = tree.get(c) else { continue };
            if child.kind == Kind::Dir || child.size >= CSV_MIN_FILE {
                let volume;
                let name = if child.kind != Kind::Hidden {
                    &child.name
                } else if &*child.name == scan_core::HIDDEN_SPACE {
                    "(hidden space)"
                } else {
                    volume = format!("(volume {})", child.name);
                    &volume
                };
                let p = if path.ends_with(sep) {
                    format!("{path}{name}")
                } else {
                    format!("{path}{sep}{name}")
                };
                stack.push((c, p));
            }
        }
    }
    Ok(rows)
}

fn quote(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// YYYY-MM-DD (UTC) for a time in nanoseconds since the Unix epoch.
fn date(ns: i64) -> String {
    if ns <= 0 {
        return String::new();
    }
    // Days to civil date (Howard Hinnant's algorithm).
    let z = ns.div_euclid(86_400 * 1_000_000_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_sizes_format_like_a_spreadsheet_expects() {
        assert_eq!(date(0), "");
        assert_eq!(date(1_700_000_000 * 1_000_000_000), "2023-11-14");
        assert_eq!(date(951_782_400 * 1_000_000_000), "2000-02-29");
        assert_eq!(human(999), "999 B");
        assert_eq!(human(1_500_000), "1.5 MB");
        assert_eq!(quote("a,b"), "\"a,b\"");
        assert_eq!(quote("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(quote("plain"), "plain");
    }

    #[test]
    fn csv_lists_folders_and_big_files_and_suggestions_find_places() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("proj/node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join(".cache/thing")).unwrap();
        std::fs::create_dir_all(root.join("Library/Caches/thing")).unwrap();
        std::fs::write(
            root.join("proj/node_modules/pkg/big.js"),
            vec![1u8; 30_000_000],
        )
        .unwrap();
        std::fs::write(root.join(".cache/thing/blob"), vec![2u8; 25_000_000]).unwrap();
        std::fs::write(
            root.join("Library/Caches/thing/blob"),
            vec![2u8; 25_000_000],
        )
        .unwrap();
        std::fs::write(root.join("small, \"odd\".txt"), b"x").unwrap();
        let tree = scan_core::scan(root, &Default::default(), &scan_core::Progress::new()).unwrap();

        let mut buf = Vec::new();
        let rows = write_csv(&tree, 0, &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.starts_with("\u{feff}Path,Type,"));
        assert!(text.contains("big.js"));
        assert!(!text.contains("odd")); // Files under 1 MB are left out.
        assert_eq!(rows, text.lines().count() - 1);

        let found = suggestions(&tree, Some(root));
        let keys: Vec<&str> = found.iter().map(|s| s.key).collect();
        assert!(keys.contains(&"node_modules"), "{keys:?}");
        #[cfg(not(windows))] // Windows has no "caches" suggestion.
        assert!(keys.contains(&"caches"), "{keys:?}");
        let nm = found.iter().find(|s| s.key == "node_modules").unwrap();
        assert_eq!(nm.count, 1);
        assert!(nm.size >= 30_000_000);
    }

    fn write(root: &Path, rel: &str, bytes: usize) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![7u8; bytes]).unwrap();
    }

    fn scan(root: &Path) -> Tree {
        scan_core::scan(root, &Default::default(), &scan_core::Progress::new()).unwrap()
    }

    const BIG: usize = 22_000_000;

    #[test]
    fn cargo_target_needs_a_cargo_toml_next_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "rust-app/Cargo.toml", 10);
        write(root, "rust-app/target/debug/app", BIG);
        // A crate inside the build output is not a second match.
        write(root, "rust-app/target/package/x/Cargo.toml", 10);
        write(root, "rust-app/target/package/x/target/y", 10);
        // Maven and other tools also use `target`; without Cargo.toml it stays.
        write(root, "java-app/pom.xml", 10);
        write(root, "java-app/target/app.jar", BIG);
        write(root, "notes/target/plan.txt", BIG);
        let tree = scan(root);

        let found = suggestions(&tree, Some(root));
        let target = found.iter().find(|s| s.key == "cargo_target").unwrap();
        assert_eq!(target.count, 1);
        assert!(target.folders && target.dev && !target.info);
        assert!(tree
            .path_of(target.ids[0])
            .ends_with(Path::new("rust-app").join("target")));
    }

    #[test]
    fn python_venvs_hold_pyvenv_cfg_and_caches_inside_them_are_not_counted_twice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "api/.venv/pyvenv.cfg", 10);
        write(
            root,
            "api/.venv/lib/site-packages/big/__pycache__/m.pyc",
            BIG,
        );
        write(root, "tool/venv/pyvenv.cfg", 10);
        write(root, "tool/venv/lib/blob", BIG);
        // Called venv, but not a virtual environment (no pyvenv.cfg).
        write(root, "docs/venv/photo.jpg", BIG);
        // A virtual environment with a name of its own (pipx, ...) stays.
        write(root, ".local/pipx/venvs/black/pyvenv.cfg", 10);
        write(root, ".local/pipx/venvs/black/lib/blob", BIG);
        write(root, "api/src/__pycache__/app.pyc", BIG);
        let tree = scan(root);

        let found = suggestions(&tree, Some(root));
        let venv = found.iter().find(|s| s.key == "python_venv").unwrap();
        assert_eq!(venv.count, 2);
        let paths: Vec<PathBuf> = venv.ids.iter().map(|&id| tree.path_of(id)).collect();
        for want in [
            Path::new("api").join(".venv"),
            Path::new("tool").join("venv"),
        ] {
            assert!(paths.iter().any(|p| p.ends_with(&want)), "{paths:?}");
        }
        let pyc = found.iter().find(|s| s.key == "pycache").unwrap();
        assert_eq!(pyc.count, 1, "the one inside .venv is part of the venv");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tool_managed_space_comes_with_a_command_and_nothing_to_collect() {
        use std::io::{Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Docker's disk image is sparse: only the written part counts.
        let raw = root.join("Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw");
        std::fs::create_dir_all(raw.parent().unwrap()).unwrap();
        let mut f = std::fs::File::create(&raw).unwrap();
        f.set_len(8_000_000_000).unwrap();
        f.seek(SeekFrom::Start(1_000_000)).unwrap();
        f.write_all(&vec![1u8; BIG]).unwrap();
        drop(f);
        write(
            root,
            "Library/Developer/Xcode/iOS DeviceSupport/18.2/Symbols",
            BIG,
        );
        write(
            root,
            "Library/Developer/CoreSimulator/Devices/ABC/data",
            BIG,
        );
        write(root, ".lmstudio/models/a/model.gguf", BIG);
        write(
            root,
            ".cache/lm-studio/models/b/model.gguf",
            BIG + 2_000_000,
        );
        let mut tree = scan(root);
        tree.add_hidden_space(30_000_000_000, &[("Nix Store".into(), 9_000_000_000)]);

        let found = suggestions(&tree, Some(root));
        let get = |key: &str| found.iter().find(|s| s.key == key).unwrap();
        // Docker's disk image: shown with what is inside, no prune command
        // (`docker system prune` leaves volumes).
        let docker = get("vm_image");
        assert_eq!(docker.tool, Some(crate::vmimages::Tool::DockerDesktop));
        assert_eq!(docker.command, None);
        assert!(docker.info && docker.ids.is_empty() && docker.dev);
        assert!(docker.size >= BIG as u64 && docker.size < 100_000_000);
        assert_eq!(docker.count, 1);
        assert_eq!(docker.focus, tree.find_path(&raw));
        let nix = get("nix_store");
        assert_eq!(nix.size, 9_000_000_000);
        assert_eq!(nix.command, Some("nix-collect-garbage -d"));
        assert_eq!(
            get("simulators").command,
            Some("xcrun simctl delete unavailable")
        );
        let support = get("device_support");
        assert!(support.command.is_none() && !support.info && support.ids.len() == 1);
        // Two LM Studio folders: one suggestion, the larger one.
        assert_eq!(found.iter().filter(|s| s.key == "lm_studio").count(), 1);
        assert!(get("lm_studio")
            .path
            .as_ref()
            .unwrap()
            .contains("lm-studio"));
    }
}
