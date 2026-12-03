//! Disk images of container and VM tools (OrbStack, Docker Desktop, Colima,
//! Podman, Rancher Desktop). Each keeps everything in one large sparse file,
//! which a scan can only show as a single block. This module recognizes
//! those files by path, asks the tool what is inside (images, containers,
//! volumes, build cache, Linux machines), and runs the few cleanup commands
//! the user can start from the app.
//!
//! How the app stays safe here (see also CLAUDE.md):
//! - Only commands built in this file run. The UI sends an action id
//!   ([`Action`]), never a command line, and there is no shell: arguments go
//!   to [`std::process::Command`] as an array.
//! - Binaries are looked up in known places (GUI apps get a minimal `PATH`)
//!   and must be executable files. When none is found nothing runs.
//! - Nothing runs unless the tool is already running, checked without
//!   starting it: its socket must accept a connection, and for OrbStack its
//!   control socket too and `orbctl status` must say "Running" (the docker
//!   CLI talking to OrbStack's socket could otherwise start it).
//! - Every command is pointed at the image's own engine (`DOCKER_HOST`), has
//!   a timeout, and runs outside the tree lock on a blocking thread. Output
//!   is parsed defensively; any failure means "breakdown unavailable".
//! - Deleting a Linux machine is never run: the app only shows the command.
//!
//! The breakdown is not part of the tree. Views get it added on the fly
//! ([`overlay_view`], [`overlay_list`]): synthetic nodes (kind `"part"`, id
//! -1) below the image, sized so they add up to the image's size on disk as
//! the tree has it at that moment. Saving, loading, live refreshes and
//! Changes therefore never see them.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use scan_core::{Category, Kind, NodeId, PartInfo, Tree, ViewNode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

use crate::{AppState, CmdResult};

/// Listing what is inside (`docker system df`, `orbctl list`).
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// `orbctl status`: answers right away when OrbStack runs.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// A prune can take a while on a large engine.
const ACTION_TIMEOUT: Duration = Duration::from_secs(600);
/// A breakdown younger than this is reused unless the UI asks for a new one.
const FRESH_FOR: Duration = Duration::from_secs(60);
/// Most bytes of output read from a command.
const MAX_OUTPUT: u64 = 32 * 1024 * 1024;
/// Most Linux machines asked about (one `orbctl info` each).
const MAX_MACHINES: usize = 50;
/// Names listed in the confirm dialog of an action.
const MAX_NAMES: usize = 50;
/// Items per part in the list.
const LIST_ITEMS: usize = 500;

// ------------------------------------------------------------------ tools and their images

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Tool {
    #[serde(rename = "orbstack")]
    OrbStack,
    #[serde(rename = "docker_desktop")]
    DockerDesktop,
    #[serde(rename = "colima")]
    Colima,
    #[serde(rename = "podman")]
    Podman,
    #[serde(rename = "rancher")]
    Rancher,
}

impl Tool {
    pub fn key(self) -> &'static str {
        match self {
            Tool::OrbStack => "orbstack",
            Tool::DockerDesktop => "docker_desktop",
            Tool::Colima => "colima",
            Tool::Podman => "podman",
            Tool::Rancher => "rancher",
        }
    }
}

/// Where a tool's engine listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// A Unix socket (macOS, Linux).
    Unix(PathBuf),
    /// A Windows named pipe, by name.
    Pipe(String),
}

impl Endpoint {
    fn docker_host(&self) -> String {
        match self {
            Endpoint::Unix(p) => format!("unix://{}", p.display()),
            Endpoint::Pipe(name) => format!("npipe:////./pipe/{name}"),
        }
    }
}

/// Which files are a tool's disk image.
#[derive(Clone, Debug)]
pub enum Files {
    /// These exact paths.
    Exact(Vec<PathBuf>),
    /// Files with one of these extensions directly in one of these folders
    /// (Podman names its images after the machine and its OS version).
    InFolders(Vec<PathBuf>, &'static [&'static str]),
}

/// OrbStack's control files.
#[derive(Clone, Debug)]
pub struct Orb {
    /// Where `orbctl` may be.
    pub bins: Vec<PathBuf>,
    /// Accepts connections only while OrbStack runs.
    pub control: Endpoint,
}

/// A tool's disk image and how to ask what is inside.
#[derive(Clone, Debug)]
pub struct Spec {
    pub tool: Tool,
    pub files: Files,
    /// The engine whose data is in the image, first that accepts a
    /// connection wins. Empty: the app cannot tell which engine it is.
    pub engines: Vec<Endpoint>,
    /// Where the docker CLI may be, in order of preference.
    pub docker_bins: Vec<PathBuf>,
    /// OrbStack: its CLI and control socket (also lists Linux machines).
    pub orb: Option<Orb>,
    /// Not this image when this file exists too (Colima keeps Docker's data
    /// on a separate disk since 0.6; the VM's own disk then holds none).
    pub unless: Option<PathBuf>,
}

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

/// Known disk images for an operating system (`std::env::consts::OS`).
/// `tmp` is the user's temp folder (Podman's API socket), `env` reads an
/// environment variable (Windows program folders).
pub fn specs_for(
    os: &str,
    home: &Path,
    tmp: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<Spec> {
    let h = |p: &str| home.join(p);
    match os {
        "macos" => {
            let apps = |p: &str| {
                [
                    PathBuf::from("/Applications").join(p),
                    h("Applications").join(p),
                ]
            };
            let mut generic = paths(&[
                "/usr/local/bin/docker",
                "/opt/homebrew/bin/docker",
                "/opt/local/bin/docker",
            ]);
            generic.push(h(".docker/bin/docker"));
            generic.extend(apps("Docker.app/Contents/Resources/bin/docker"));
            generic.extend(apps("OrbStack.app/Contents/MacOS/xbin/docker"));
            generic.push(h(".orbstack/bin/docker"));
            generic.push(h(".rd/bin/docker"));
            let first = |mut own: Vec<PathBuf>| {
                own.extend(generic.iter().cloned());
                own
            };
            let orbstack = h("Library/Group Containers/HUAQ24HBR6.dev.orbstack/data");
            let colima_data = h(".colima/_lima/_disks/colima/datadisk");
            let podman = h(".local/share/containers/podman/machine");
            let mut orbctl: Vec<PathBuf> = apps("OrbStack.app/Contents/MacOS/bin/orbctl").into();
            orbctl.push(h(".orbstack/bin/orbctl"));
            orbctl.extend(paths(&[
                "/usr/local/bin/orbctl",
                "/opt/homebrew/bin/orbctl",
            ]));
            vec![
                Spec {
                    tool: Tool::OrbStack,
                    files: Files::Exact(vec![
                        orbstack.join("data.img.raw"),
                        orbstack.join("data.img"),
                    ]),
                    engines: vec![Endpoint::Unix(h(".orbstack/run/docker.sock"))],
                    docker_bins: first(
                        apps("OrbStack.app/Contents/MacOS/xbin/docker")
                            .into_iter()
                            .chain([h(".orbstack/bin/docker")])
                            .collect(),
                    ),
                    orb: Some(Orb {
                        bins: orbctl,
                        control: Endpoint::Unix(h(".orbstack/run/vmcontrol.sock")),
                    }),
                    unless: None,
                },
                Spec {
                    tool: Tool::DockerDesktop,
                    files: Files::Exact(vec![
                        h("Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw"),
                        h("Library/Containers/com.docker.docker/Data/vms/0/data/Docker.qcow2"),
                    ]),
                    engines: vec![Endpoint::Unix(h(".docker/run/docker.sock"))],
                    docker_bins: first(apps("Docker.app/Contents/Resources/bin/docker").into()),
                    orb: None,
                    unless: None,
                },
                Spec {
                    tool: Tool::Colima,
                    files: Files::Exact(vec![colima_data.clone()]),
                    engines: vec![Endpoint::Unix(h(".colima/default/docker.sock"))],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: None,
                },
                Spec {
                    tool: Tool::Colima,
                    files: Files::Exact(vec![h(".colima/_lima/colima/diffdisk")]),
                    engines: vec![Endpoint::Unix(h(".colima/default/docker.sock"))],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: Some(colima_data),
                },
                Spec {
                    tool: Tool::Podman,
                    files: Files::InFolders(
                        vec![
                            podman.join("applehv"),
                            podman.join("libkrun"),
                            podman.join("qemu"),
                        ],
                        &["raw", "qcow2", "img"],
                    ),
                    engines: vec![
                        Endpoint::Unix(tmp.join("podman/podman-machine-default-api.sock")),
                        Endpoint::Unix(podman.join("podman.sock")),
                        Endpoint::Unix(podman.join("qemu/podman.sock")),
                    ],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: None,
                },
                Spec {
                    tool: Tool::Rancher,
                    files: Files::Exact(vec![h(
                        "Library/Application Support/rancher-desktop/lima/0/diffdisk",
                    )]),
                    engines: vec![Endpoint::Unix(h(".rd/docker.sock"))],
                    docker_bins: first(
                        [h(".rd/bin/docker")]
                            .into_iter()
                            .chain(apps(
                                "Rancher Desktop.app/Contents/Resources/resources/darwin/bin/docker",
                            ))
                            .collect(),
                    ),
                    orb: None,
                    unless: None,
                },
            ]
        }
        "windows" => {
            let local = env("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| h("AppData/Local"));
            let program = env("ProgramFiles")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("C:/Program Files"));
            let generic = vec![
                program.join("Docker/Docker/resources/bin/docker.exe"),
                program.join("Docker/cli/docker.exe"),
                h(".rd/bin/docker.exe"),
                local.join("Programs/Rancher Desktop/resources/resources/win32/bin/docker.exe"),
                program.join("RedHat/Podman/docker.exe"),
            ];
            vec![
                Spec {
                    tool: Tool::DockerDesktop,
                    files: Files::Exact(vec![
                        local.join("Docker/wsl/disk/docker_data.vhdx"),
                        local.join("Docker/wsl/data/ext4.vhdx"),
                    ]),
                    engines: vec![Endpoint::Pipe("docker_engine".into())],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: None,
                },
                Spec {
                    tool: Tool::Podman,
                    files: Files::Exact(vec![h(
                        ".local/share/containers/podman/machine/wsl/wsldist/podman-machine-default/ext4.vhdx",
                    )]),
                    engines: vec![Endpoint::Pipe("podman-machine-default".into())],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: None,
                },
                // Its engine shares Docker Desktop's pipe name, so the app
                // cannot tell whose engine answers: recognized, not asked.
                Spec {
                    tool: Tool::Rancher,
                    files: Files::Exact(vec![local.join("rancher-desktop/distro-data/ext4.vhdx")]),
                    engines: Vec::new(),
                    docker_bins: generic,
                    orb: None,
                    unless: None,
                },
            ]
        }
        _ => {
            let mut generic = paths(&[
                "/usr/bin/docker",
                "/usr/local/bin/docker",
                "/snap/bin/docker",
                "/home/linuxbrew/.linuxbrew/bin/docker",
            ]);
            generic.push(h(".docker/bin/docker"));
            generic.push(h(".rd/bin/docker"));
            let colima_data = h(".colima/_lima/_disks/colima/datadisk");
            vec![
                Spec {
                    tool: Tool::DockerDesktop,
                    files: Files::Exact(vec![h(".docker/desktop/vms/0/data/Docker.raw")]),
                    engines: vec![Endpoint::Unix(h(".docker/desktop/docker.sock"))],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: None,
                },
                Spec {
                    tool: Tool::Colima,
                    files: Files::Exact(vec![colima_data.clone()]),
                    engines: vec![Endpoint::Unix(h(".colima/default/docker.sock"))],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: None,
                },
                Spec {
                    tool: Tool::Colima,
                    files: Files::Exact(vec![h(".colima/_lima/colima/diffdisk")]),
                    engines: vec![Endpoint::Unix(h(".colima/default/docker.sock"))],
                    docker_bins: generic.clone(),
                    orb: None,
                    unless: Some(colima_data),
                },
                Spec {
                    tool: Tool::Rancher,
                    files: Files::Exact(vec![h(".local/share/rancher-desktop/lima/0/diffdisk")]),
                    engines: vec![Endpoint::Unix(h(".rd/docker.sock"))],
                    docker_bins: generic,
                    orb: None,
                    unless: None,
                },
            ]
        }
    }
}

/// Known disk images on this system.
pub fn specs(home: &Path) -> Vec<Spec> {
    specs_for(std::env::consts::OS, home, &std::env::temp_dir(), &|k| {
        std::env::var(k).ok()
    })
}

/// The disk images of `specs` the scan holds, as (file, spec).
pub fn find_in_tree<'a>(tree: &Tree, specs: &'a [Spec]) -> Vec<(NodeId, &'a Spec)> {
    let is_file = |id: NodeId| tree.get(id).is_some_and(|n| n.kind == Kind::File);
    let mut out = Vec::new();
    for spec in specs {
        if spec
            .unless
            .as_deref()
            .is_some_and(|p| tree.find_path(p).is_some())
        {
            continue;
        }
        match &spec.files {
            Files::Exact(list) => out.extend(
                list.iter()
                    .filter_map(|p| tree.find_path(p))
                    .filter(|&id| is_file(id))
                    .map(|id| (id, spec)),
            ),
            Files::InFolders(dirs, exts) => {
                for dir in dirs {
                    let Some(node) = tree.find_path(dir).and_then(|d| tree.get(d)) else {
                        continue;
                    };
                    for &c in &node.children {
                        let Some(n) = tree.get(c) else { continue };
                        let ext = Path::new(&*n.name)
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("");
                        if n.kind == Kind::File && exts.contains(&ext) {
                            out.push((c, spec));
                        }
                    }
                }
            }
        }
    }
    out.retain(|&(id, _)| tree.get(id).is_some_and(|n| n.size > 0));
    out
}

// ------------------------------------------------------------------ running commands

/// Runs commands and checks sockets; tests use a fake one.
pub trait Runner: Sync {
    /// Runs `bin` with `args` (no shell) and returns its standard output, or
    /// an error when it fails, cannot start or takes longer than `timeout`.
    fn run(
        &self,
        bin: &Path,
        args: &[&str],
        env: &[(&str, String)],
        timeout: Duration,
    ) -> Result<String, String>;

    /// Whether something listens at `endpoint`. Connects without sending
    /// anything, so nothing is started by it.
    fn connects(&self, endpoint: &Endpoint) -> bool;
}

/// The real system.
pub struct System;

impl Runner for System {
    fn run(
        &self,
        bin: &Path,
        args: &[&str],
        env: &[(&str, String)],
        timeout: Duration,
    ) -> Result<String, String> {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("DOCKER_CONTEXT");
        for (k, v) in env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let reader = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(p) = pipe {
                    let _ = p.take(MAX_OUTPUT).read_to_end(&mut buf);
                }
                buf
            })
        };
        let out = reader(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let err = reader(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("timed out".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(e) => return Err(e.to_string()),
            }
        };
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        if !status.success() {
            let msg = String::from_utf8_lossy(&stderr);
            let line = msg.lines().map(str::trim).find(|l| !l.is_empty());
            return Err(line.unwrap_or("command failed").chars().take(300).collect());
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    fn connects(&self, endpoint: &Endpoint) -> bool {
        match endpoint {
            #[cfg(unix)]
            Endpoint::Unix(path) => {
                path.exists() && std::os::unix::net::UnixStream::connect(path).is_ok()
            }
            #[cfg(windows)]
            Endpoint::Pipe(name) => Path::new(&format!(r"\\.\pipe\{name}")).exists(),
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }
}

/// An executable file (not a folder, and on Unix with an execute bit).
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The first executable of `candidates`, as given: links are not resolved
/// (OrbStack's `docker` is a link to a tool that looks at its own name).
pub fn find_bin(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|p| p.is_absolute() && is_executable(p))
        .cloned()
}

fn docker_env(endpoint: &Endpoint, docker: &Path) -> Vec<(&'static str, String)> {
    // The CLI's own folder first, for its helpers; a GUI app's PATH is short.
    let mut path = docker
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let sep = if cfg!(windows) { ';' } else { ':' };
    if let Ok(rest) = std::env::var("PATH") {
        path.push(sep);
        path.push_str(&rest);
    }
    vec![
        ("DOCKER_HOST", endpoint.docker_host()),
        ("DOCKER_CLI_HINTS", "false".into()),
        ("PATH", path),
    ]
}

// ------------------------------------------------------------------ breakdown

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The tool answered: `groups` says what is inside.
    Ok,
    /// No CLI found: nothing was run.
    NotInstalled,
    /// The tool is not running: nothing was asked (asking could start it).
    Stopped,
    /// It runs, but asking failed (see `error`), or the app cannot tell which
    /// engine the image belongs to.
    Unavailable,
}

impl Status {
    fn key(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::NotInstalled => "not_installed",
            Status::Stopped => "stopped",
            Status::Unavailable => "unavailable",
        }
    }
}

/// One thing inside the image (a volume, an image, a machine, ...).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Item {
    /// `"volume"`, `"image"`, `"container"`, `"cache"`, `"machine"`; without
    /// a name: `"shared_layers"` (layers several images share),
    /// `"cache_other"` and `"volumes_other"` (what the totals hold beyond
    /// the listed items).
    pub key: &'static str,
    pub name: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_use: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Command the user can copy to remove it (machines; never run).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// Items of one kind; its size is the sum of theirs.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Group {
    /// `"volumes"`, `"images"`, `"containers"`, `"build_cache"`, `"machines"`.
    pub key: &'static str,
    pub size: u64,
    pub items: Vec<Item>,
}

impl Group {
    fn new(key: &'static str, mut items: Vec<Item>) -> Self {
        items.sort_by_key(|i| std::cmp::Reverse(i.size));
        Group {
            key,
            size: items.iter().map(|i| i.size).sum(),
            items,
        }
    }
}

/// The cleanup commands the app can run. The UI sends the id; the command
/// line is built here from fixed arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)] // Named after the docker commands.
pub enum Action {
    /// Volumes no container uses (named ones too).
    VolumePrune,
    /// Images no container uses.
    ImagePrune,
    /// All build cache.
    BuilderPrune,
    /// Stopped containers.
    ContainerPrune,
}

impl Action {
    pub const ALL: [Action; 4] = [
        Action::VolumePrune,
        Action::ImagePrune,
        Action::BuilderPrune,
        Action::ContainerPrune,
    ];

    /// The action for an id the UI sent; anything else is refused.
    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.id() == id)
    }

    pub fn id(self) -> &'static str {
        match self {
            Action::VolumePrune => "volume_prune",
            Action::ImagePrune => "image_prune",
            Action::BuilderPrune => "builder_prune",
            Action::ContainerPrune => "container_prune",
        }
    }

    /// Arguments for the docker CLI (`--force`: the app asked already).
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Action::VolumePrune => &["volume", "prune", "--all", "--force"],
            Action::ImagePrune => &["image", "prune", "--all", "--force"],
            Action::BuilderPrune => &["builder", "prune", "--all", "--force"],
            Action::ContainerPrune => &["container", "prune", "--force"],
        }
    }

    /// How the command reads in a terminal (shown in the UI).
    pub fn command(self) -> &'static str {
        match self {
            Action::VolumePrune => "docker volume prune -a",
            Action::ImagePrune => "docker image prune -a",
            Action::BuilderPrune => "docker builder prune -a",
            Action::ContainerPrune => "docker container prune",
        }
    }
}

/// A cleanup the user can run, with what it removes.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Offer {
    pub action: Action,
    pub command: &'static str,
    /// About how much it frees inside the image, as the tool reports it.
    pub frees: u64,
    /// How many things it removes.
    pub count: usize,
    /// Their names (the first [`MAX_NAMES`]).
    pub names: Vec<String>,
}

/// What a disk image holds, as its tool reports it.
#[derive(Clone, Debug, Serialize)]
pub struct Breakdown {
    pub tool: Tool,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub groups: Vec<Group>,
    pub offers: Vec<Offer>,
    /// When it was asked, in milliseconds since the Unix epoch.
    pub measured_ms: i64,
}

impl Breakdown {
    fn empty(tool: Tool, status: Status) -> Self {
        Breakdown {
            tool,
            status,
            error: None,
            groups: Vec::new(),
            offers: Vec::new(),
            measured_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64),
        }
    }
}

/// Bytes for a size as docker prints it ("743MB", "12.3kB", "0B",
/// "689.1MB (11%)", "1.5 GiB"). None for "N/A" and anything unexpected.
pub fn parse_size(text: &str) -> Option<u64> {
    let first = text.split('(').next()?.trim().replace(' ', "");
    let end = first
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(first.len());
    let (num, unit) = first.split_at(end);
    let n: f64 = num.parse().ok()?;
    let mult = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "kb" | "k" => 1e3,
        "mb" | "m" => 1e6,
        "gb" | "g" => 1e9,
        "tb" | "t" => 1e12,
        "pb" => 1e15,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    (n.is_finite() && n >= 0.0).then(|| (n * mult).round() as u64)
}

/// A field that docker prints as a string or a number.
fn text(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn number(v: &Value, key: &str) -> Option<u64> {
    match v.get(key)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn size_of(v: &Value, key: &str) -> Option<u64> {
    match v.get(key)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => parse_size(s),
        _ => None,
    }
}

/// Totals per kind from `docker system df --format json`: (size, reclaimable).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub images: Option<(u64, u64)>,
    pub containers: Option<(u64, u64)>,
    pub volumes: Option<(u64, u64)>,
    pub build_cache: Option<(u64, u64)>,
}

/// One JSON object per line (or, in some versions, one array).
fn json_records(out: &str) -> Vec<Value> {
    if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(out.trim()) {
        return list;
    }
    out.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(Value::is_object)
        .collect()
}

pub fn parse_df_totals(out: &str) -> Option<Totals> {
    let mut t = Totals::default();
    let mut any = false;
    for rec in json_records(out) {
        let Some(size) = size_of(&rec, "Size") else {
            continue;
        };
        let reclaimable = size_of(&rec, "Reclaimable").unwrap_or(0).min(size);
        let slot = match text(&rec, "Type").as_deref() {
            Some("Images") => &mut t.images,
            Some("Containers") => &mut t.containers,
            Some("Local Volumes") | Some("Volumes") => &mut t.volumes,
            Some("Build Cache") => &mut t.build_cache,
            _ => continue,
        };
        *slot = Some((size, reclaimable));
        any = true;
    }
    any.then_some(t)
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerImage {
    pub name: String,
    /// Bytes no other image shares.
    pub unique: u64,
    /// Containers using it (stopped ones too); None when unknown.
    pub containers: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerContainer {
    pub name: String,
    pub size: u64,
    pub running: bool,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerVolume {
    pub name: String,
    pub size: u64,
    /// Containers that use it; None when unknown.
    pub links: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerCache {
    pub name: String,
    pub size: u64,
    pub in_use: bool,
}

/// `docker system df -v --format json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verbose {
    pub images: Vec<DockerImage>,
    pub containers: Vec<DockerContainer>,
    pub volumes: Vec<DockerVolume>,
    pub cache: Vec<DockerCache>,
}

fn short_id(id: &str) -> String {
    id.trim_start_matches("sha256:").chars().take(12).collect()
}

fn list<'a>(root: &'a Value, key: &str) -> &'a [Value] {
    root.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub fn parse_df_verbose(out: &str) -> Option<Verbose> {
    let root: Value = serde_json::from_str(out.trim()).ok()?;
    if !root.is_object() {
        return None;
    }
    let mut v = Verbose::default();
    for i in list(&root, "Images") {
        let repo = text(i, "Repository").filter(|r| r != "<none>" && !r.is_empty());
        let tag = text(i, "Tag").filter(|t| t != "<none>" && !t.is_empty());
        let name = match (repo, tag) {
            (Some(r), Some(t)) => format!("{r}:{t}"),
            (Some(r), None) => r,
            _ => short_id(&text(i, "ID").unwrap_or_default()),
        };
        let Some(unique) = size_of(i, "UniqueSize").or_else(|| size_of(i, "Size")) else {
            continue;
        };
        v.images.push(DockerImage {
            name,
            unique,
            containers: number(i, "Containers"),
        });
    }
    for c in list(&root, "Containers") {
        let name = text(c, "Names")
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| short_id(&text(c, "ID").unwrap_or_default()));
        let state = text(c, "State").unwrap_or_default();
        v.containers.push(DockerContainer {
            name,
            size: size_of(c, "Size").unwrap_or(0),
            running: matches!(state.as_str(), "running" | "paused" | "restarting"),
            status: text(c, "Status").unwrap_or(state),
        });
    }
    for vol in list(&root, "Volumes") {
        let Some(name) = text(vol, "Name") else {
            continue;
        };
        v.volumes.push(DockerVolume {
            name,
            size: size_of(vol, "Size").unwrap_or(0),
            links: number(vol, "Links"),
        });
    }
    for b in list(&root, "BuildCache") {
        let desc = text(b, "Description").filter(|d| !d.trim().is_empty());
        let name = desc.unwrap_or_else(|| {
            format!(
                "{} {}",
                text(b, "CacheType").unwrap_or_default(),
                short_id(&text(b, "ID").unwrap_or_default())
            )
            .trim()
            .to_string()
        });
        v.cache.push(DockerCache {
            name: name.chars().take(120).collect(),
            size: size_of(b, "Size").unwrap_or(0),
            in_use: text(b, "InUse").is_some_and(|s| s == "true"),
        });
    }
    Some(v)
}

/// Machines from `orbctl list -f json`: (name, state).
pub fn parse_orb_list(out: &str) -> Option<Vec<(String, String)>> {
    let root: Value = serde_json::from_str(out.trim()).ok()?;
    let list = root.as_array()?;
    Some(
        list.iter()
            .filter_map(|m| {
                let rec = m.get("record").unwrap_or(m);
                let name = text(rec, "name")?;
                Some((name, text(rec, "state").unwrap_or_default()))
            })
            .collect(),
    )
}

/// A machine's disk usage from `orbctl info <name> -f json`.
pub fn parse_orb_info_size(out: &str) -> Option<u64> {
    let root: Value = serde_json::from_str(out.trim()).ok()?;
    size_of(&root, "disk_size").or_else(|| size_of(root.get("record")?, "disk_size"))
}

/// `orbctl status` says it runs.
pub fn parse_orb_status(out: &str) -> bool {
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .is_some_and(|l| l.eq_ignore_ascii_case("running"))
}

/// What a prune reports at its end ("Total reclaimed space: 1.2GB", or
/// "Total: 1.2GB" for build cache).
pub fn parse_reclaimed(out: &str) -> Option<u64> {
    out.lines().rev().find_map(|l| {
        let l = l.trim();
        let rest = l
            .strip_prefix("Total reclaimed space:")
            .or_else(|| l.strip_prefix("Total:"))?;
        parse_size(rest)
    })
}

/// Machine names are passed to `orbctl` as one argument; only plain ones.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn names(list: impl Iterator<Item = String>) -> Vec<String> {
    list.take(MAX_NAMES).collect()
}

/// Parts and cleanups from what docker reported.
pub fn docker_parts(
    totals: Option<&Totals>,
    verbose: Option<&Verbose>,
) -> (Vec<Group>, Vec<Offer>) {
    let mut groups = Vec::new();
    let mut offers = Vec::new();
    let empty = Verbose::default();
    let v = verbose.unwrap_or(&empty);
    let item = |key, name: String, size, in_use, detail| Item {
        key,
        name,
        size,
        in_use,
        detail,
        command: None,
    };

    // Volumes.
    let mut vols: Vec<Item> = v
        .volumes
        .iter()
        .map(|d| {
            item(
                "volume",
                d.name.clone(),
                d.size,
                d.links.map(|l| l > 0),
                None,
            )
        })
        .collect();
    if vols.is_empty() {
        if let Some((size, _)) = totals.and_then(|t| t.volumes).filter(|t| t.0 > 0) {
            vols.push(item("volumes_other", String::new(), size, None, None));
        }
    }
    let unused: Vec<&DockerVolume> = v.volumes.iter().filter(|d| d.links == Some(0)).collect();
    if !unused.is_empty() {
        offers.push(Offer {
            action: Action::VolumePrune,
            command: Action::VolumePrune.command(),
            frees: unused.iter().map(|d| d.size).sum(),
            count: unused.len(),
            names: names(unused.iter().map(|d| d.name.clone())),
        });
    }
    groups.push(Group::new("volumes", vols));

    // Images: each with the bytes only it has; layers several share are
    // one more item, so the group adds up to docker's total.
    let mut imgs: Vec<Item> = v
        .images
        .iter()
        .map(|d| {
            item(
                "image",
                d.name.clone(),
                d.unique,
                d.containers.map(|c| c > 0),
                None,
            )
        })
        .collect();
    let unique: u64 = imgs.iter().map(|i| i.size).sum();
    if let Some((total, _)) = totals.and_then(|t| t.images) {
        if total > unique {
            imgs.push(item(
                "shared_layers",
                String::new(),
                total - unique,
                None,
                None,
            ));
        }
    }
    let unused: Vec<&DockerImage> = v
        .images
        .iter()
        .filter(|d| d.containers == Some(0))
        .collect();
    if !unused.is_empty() {
        let listed: u64 = unused.iter().map(|d| d.unique).sum();
        offers.push(Offer {
            action: Action::ImagePrune,
            command: Action::ImagePrune.command(),
            frees: totals
                .and_then(|t| t.images)
                .map_or(listed, |(_, r)| r.max(listed)),
            count: unused.len(),
            names: names(unused.iter().map(|d| d.name.clone())),
        });
    }
    groups.push(Group::new("images", imgs));

    // Containers (their writable layers).
    let ctrs: Vec<Item> = v
        .containers
        .iter()
        .map(|d| {
            item(
                "container",
                d.name.clone(),
                d.size,
                Some(d.running),
                Some(d.status.clone()).filter(|s| !s.is_empty()),
            )
        })
        .collect();
    let stopped: Vec<&DockerContainer> = v.containers.iter().filter(|d| !d.running).collect();
    if !stopped.is_empty() {
        offers.push(Offer {
            action: Action::ContainerPrune,
            command: Action::ContainerPrune.command(),
            frees: stopped.iter().map(|d| d.size).sum(),
            count: stopped.len(),
            names: names(stopped.iter().map(|d| d.name.clone())),
        });
    }
    groups.push(Group::new("containers", ctrs));

    // Build cache.
    let mut cache: Vec<Item> = v
        .cache
        .iter()
        .map(|d| item("cache", d.name.clone(), d.size, Some(d.in_use), None))
        .collect();
    let listed: u64 = cache.iter().map(|i| i.size).sum();
    let total = totals.and_then(|t| t.build_cache).map_or(listed, |t| t.0);
    if total > listed {
        cache.push(item(
            "cache_other",
            String::new(),
            total - listed,
            None,
            None,
        ));
    }
    if total > 0 {
        offers.push(Offer {
            action: Action::BuilderPrune,
            command: Action::BuilderPrune.command(),
            frees: total,
            count: v.cache.len().max(1),
            names: Vec::new(),
        });
    }
    groups.push(Group::new("build_cache", cache));

    groups.retain(|g| !g.items.is_empty());
    (groups, offers)
}

/// The tool's engine, when it already runs; None otherwise. Never starts
/// anything: sockets are only connected to, and `orbctl status` only runs
/// once OrbStack's control socket answers.
fn running_engine(spec: &Spec, orbctl: Option<&Path>, runner: &dyn Runner) -> Option<Endpoint> {
    if let Some(orb) = &spec.orb {
        if !runner.connects(&orb.control) {
            return None;
        }
        let out = runner.run(orbctl?, &["status"], &[], STATUS_TIMEOUT).ok()?;
        if !parse_orb_status(&out) {
            return None;
        }
    }
    spec.engines.iter().find(|e| runner.connects(e)).cloned()
}

fn orb_machines(orbctl: &Path, runner: &dyn Runner) -> Option<Group> {
    let out = runner
        .run(orbctl, &["list", "--format", "json"], &[], LIST_TIMEOUT)
        .ok()?;
    let machines = parse_orb_list(&out)?;
    let mut items = Vec::new();
    for (name, state) in machines.into_iter().take(MAX_MACHINES) {
        if !plain_name(&name) {
            continue;
        }
        let size = runner
            .run(
                orbctl,
                &["info", &name, "--format", "json"],
                &[],
                LIST_TIMEOUT,
            )
            .ok()
            .and_then(|o| parse_orb_info_size(&o))
            .unwrap_or(0);
        items.push(Item {
            key: "machine",
            command: Some(format!("orb delete {name}")),
            in_use: Some(state == "running"),
            detail: Some(state).filter(|s| !s.is_empty()),
            name,
            size,
        });
    }
    Some(Group::new("machines", items))
}

/// Asks the tool what the image holds. Runs nothing when the CLI is missing
/// or the tool is not running.
pub fn probe(spec: &Spec, runner: &dyn Runner) -> Breakdown {
    // OrbStack also needs its own CLI (the control check and machines).
    let orbctl = spec.orb.as_ref().map(|o| find_bin(&o.bins));
    let (Some(docker), false) = (find_bin(&spec.docker_bins), matches!(orbctl, Some(None))) else {
        return Breakdown::empty(spec.tool, Status::NotInstalled);
    };
    let orbctl = orbctl.flatten();
    if spec.engines.is_empty() {
        let mut bd = Breakdown::empty(spec.tool, Status::Unavailable);
        bd.error = Some("engine unknown".into());
        return bd;
    }
    let Some(engine) = running_engine(spec, orbctl.as_deref(), runner) else {
        return Breakdown::empty(spec.tool, Status::Stopped);
    };
    let env = docker_env(&engine, &docker);
    let mut error = None;
    let totals = match runner.run(
        &docker,
        &["system", "df", "--format", "json"],
        &env,
        LIST_TIMEOUT,
    ) {
        Ok(out) => parse_df_totals(&out),
        Err(e) => {
            error = Some(e);
            None
        }
    };
    let verbose = match runner.run(
        &docker,
        &["system", "df", "-v", "--format", "json"],
        &env,
        LIST_TIMEOUT,
    ) {
        Ok(out) => parse_df_verbose(&out),
        Err(e) => {
            error.get_or_insert(e);
            None
        }
    };
    let machines = orbctl.as_deref().and_then(|o| orb_machines(o, runner));
    if totals.is_none() && verbose.is_none() && machines.is_none() {
        let mut bd = Breakdown::empty(spec.tool, Status::Unavailable);
        bd.error = Some(error.unwrap_or_else(|| "unexpected output".into()));
        return bd;
    }
    let (mut groups, offers) = docker_parts(totals.as_ref(), verbose.as_ref());
    groups.extend(machines.filter(|g| !g.items.is_empty()));
    groups.sort_by_key(|g| std::cmp::Reverse(g.size));
    let mut bd = Breakdown::empty(spec.tool, Status::Ok);
    bd.groups = groups;
    bd.offers = offers;
    bd
}

/// Runs a cleanup on the image's own engine and returns what it reports
/// to have freed. Refused when the CLI is missing or the tool is not
/// running (a prune never starts it either).
pub fn run_action(spec: &Spec, action: Action, runner: &dyn Runner) -> Result<Option<u64>, String> {
    let docker = find_bin(&spec.docker_bins).ok_or("not_installed")?;
    let orbctl = match &spec.orb {
        Some(o) => Some(find_bin(&o.bins).ok_or("not_installed")?),
        None => None,
    };
    let engine = running_engine(spec, orbctl.as_deref(), runner).ok_or("not_running")?;
    let env = docker_env(&engine, &docker);
    let out = runner.run(&docker, action.args(), &env, ACTION_TIMEOUT)?;
    Ok(parse_reclaimed(&out))
}

// ------------------------------------------------------------------ fitting parts into the image

/// Part sizes scaled so they, plus the rest, add up to the image's size.
#[derive(Debug, PartialEq)]
pub struct Fitted {
    /// Per group: its size and its items' sizes, in `Breakdown::groups` order.
    pub groups: Vec<(u64, Vec<u64>)>,
    /// What the parts leave: the VM's own system, free blocks not given
    /// back yet, and anything the tool does not list.
    pub rest: u64,
    /// The tool reported more than the image takes on disk (compressed
    /// or shared data), so every part was scaled down by the same factor.
    pub scaled: bool,
}

pub fn fit(size: u64, groups: &[Group]) -> Fitted {
    let reported: u64 = groups.iter().map(|g| g.size).sum();
    let scaled = reported > size;
    let scale = |s: u64| {
        if scaled {
            (s as u128 * size as u128 / reported as u128) as u64
        } else {
            s
        }
    };
    let groups: Vec<(u64, Vec<u64>)> = groups
        .iter()
        .map(|g| {
            let items: Vec<u64> = g.items.iter().map(|i| scale(i.size)).collect();
            (items.iter().sum(), items)
        })
        .collect();
    let used: u64 = groups.iter().map(|g| g.0).sum();
    Fitted {
        rest: size - used.min(size),
        groups,
        scaled,
    }
}

fn group_label(key: &str) -> &'static str {
    match key {
        "volumes" => "Docker volumes",
        "images" => "Docker images",
        "containers" => "Containers",
        "build_cache" => "Build cache",
        "machines" => "Linux machines",
        "shared_layers" => "Shared image layers",
        "volumes_other" => "Docker volumes",
        "cache_other" => "Other build cache",
        _ => "VM system & other",
    }
}

fn part_node(name: String, size: u64, items: u64, part: PartInfo) -> ViewNode {
    ViewNode {
        id: -1,
        name,
        size,
        allocated: None,
        fair: false,
        items,
        kind: "part",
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
        part: Some(Box::new(part)),
        children: Vec::new(),
    }
}

fn smaller_items(size: u64, items: u64) -> ViewNode {
    ViewNode {
        kind: "group",
        part: None,
        ..part_node(String::new(), size, items, PartInfo::default())
    }
}

/// Marks `v` (the image's view node) and adds its parts `levels` deep:
/// 1 = the groups, 2 = also their items. Items smaller than `min_size`
/// (or beyond `max_items`) are merged into one "smaller items" node.
fn attach(v: &mut ViewNode, bd: &Breakdown, levels: u32, min_size: u64, max_items: usize) {
    v.part = Some(Box::new(PartInfo {
        key: "image",
        tool: Some(bd.tool.key()),
        status: Some(bd.status.key()),
        ..Default::default()
    }));
    if bd.status != Status::Ok {
        return;
    }
    v.has_children = true;
    if levels == 0 {
        return;
    }
    let fitted = fit(v.size, &bd.groups);
    let mut children = Vec::new();
    for (g, (gsize, sizes)) in bd.groups.iter().zip(&fitted.groups) {
        let mut node = part_node(
            group_label(g.key).into(),
            *gsize,
            g.items.len() as u64,
            PartInfo {
                key: g.key,
                reported: fitted.scaled.then_some(g.size),
                ..Default::default()
            },
        );
        node.has_children = !g.items.is_empty();
        if levels >= 2 {
            let mut rest = (0u64, 0u64);
            for (i, (item, &size)) in g.items.iter().zip(sizes).enumerate() {
                if size < min_size || i >= max_items {
                    rest.0 += size;
                    rest.1 += 1;
                    continue;
                }
                let name = if item.name.is_empty() {
                    group_label(item.key).into()
                } else {
                    item.name.clone()
                };
                node.children.push(part_node(
                    name,
                    size,
                    1,
                    PartInfo {
                        key: item.key,
                        in_use: item.in_use,
                        reported: fitted.scaled.then_some(item.size),
                        detail: item.detail.clone(),
                        command: item.command.clone(),
                        ..Default::default()
                    },
                ));
            }
            if rest.1 > 0 && (rest.0 > 0 || max_items != usize::MAX) {
                node.children.push(smaller_items(rest.0, rest.1));
            }
        }
        children.push(node);
    }
    if fitted.rest > 0 {
        children.push(part_node(
            group_label("system").into(),
            fitted.rest,
            0,
            PartInfo {
                key: "system",
                ..Default::default()
            },
        ));
    }
    children.retain(|c| c.size > 0 || max_items != usize::MAX);
    children.sort_by_key(|c| std::cmp::Reverse(c.size));
    v.children = children;
}

// ------------------------------------------------------------------ state and commands

struct Entry {
    at: Instant,
    bd: Arc<Breakdown>,
}

/// Breakdowns asked so far, by image path.
#[derive(Default)]
pub struct VmState {
    cache: Mutex<HashMap<PathBuf, Entry>>,
    /// A cleanup is running (one at a time).
    acting: AtomicBool,
}

impl VmState {
    /// Image file → its breakdown, for the images the open tree holds.
    fn by_id(&self, tree: &Tree) -> Vec<(NodeId, Arc<Breakdown>)> {
        let Ok(cache) = self.cache.lock() else {
            return Vec::new();
        };
        cache
            .iter()
            .filter_map(|(path, e)| {
                let id = tree.find_path(path)?;
                (tree.get(id)?.kind == Kind::File).then(|| (id, e.bd.clone()))
            })
            .collect()
    }

    fn store(&self, path: PathBuf, bd: Breakdown) -> Arc<Breakdown> {
        let bd = Arc::new(bd);
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(
                path,
                Entry {
                    at: Instant::now(),
                    bd: bd.clone(),
                },
            );
        }
        bd
    }

    fn fresh(&self, path: &Path) -> Option<Arc<Breakdown>> {
        let cache = self.cache.lock().ok()?;
        let e = cache.get(path)?;
        (e.at.elapsed() < FRESH_FOR).then(|| e.bd.clone())
    }
}

/// Adds the breakdowns asked so far to a view: disk images get their parts
/// as children, as deep as the view goes (`depth` below its root).
pub fn overlay_view(tree: &Tree, vm: &VmState, root: &mut ViewNode, depth: u32, min_size: u64) {
    let found = vm.by_id(tree);
    if found.is_empty() {
        return;
    }
    fn walk(v: &mut ViewNode, left: u32, found: &[(NodeId, Arc<Breakdown>)], min_size: u64) {
        if v.id >= 0 && v.kind == "file" {
            if let Some((_, bd)) = found.iter().find(|(id, _)| *id as i64 == v.id) {
                attach(v, bd, left, min_size.max(1), usize::MAX);
            }
            return;
        }
        for c in &mut v.children {
            walk(c, left.saturating_sub(1), found, min_size);
        }
    }
    walk(root, depth, &found, min_size);
}

/// The list for `id`: a disk image's parts with their items, or None when
/// `id` is not an image with a breakdown. Other lists get their images
/// marked (see [`mark_list`]).
pub fn overlay_list(tree: &Tree, vm: &VmState, id: NodeId) -> Option<Vec<ViewNode>> {
    let found = vm.by_id(tree);
    let (_, bd) = found.iter().find(|(i, _)| *i == id)?;
    let mut v = tree.view(id, 0, 0.0)?;
    attach(&mut v, bd, 2, 0, LIST_ITEMS);
    Some(v.children)
}

/// Marks the disk images in a list, so the UI can tell their state.
pub fn mark_list(tree: &Tree, vm: &VmState, list: &mut [ViewNode]) {
    let found = vm.by_id(tree);
    for v in list.iter_mut() {
        if let Some((_, bd)) = found.iter().find(|(id, _)| *id as i64 == v.id) {
            attach(v, bd, 0, 1, 0);
        }
    }
}

#[derive(Serialize)]
pub struct ImageInfo {
    id: NodeId,
    path: String,
    tool: Tool,
    size: u64,
}

fn home(app: &AppHandle) -> CmdResult<PathBuf> {
    app.path().home_dir().map_err(|e| e.to_string())
}

/// The image `id` is and how to ask about it.
fn spec_of(state: &AppState, home: &Path, id: NodeId) -> CmdResult<(PathBuf, Spec)> {
    let specs = specs(home);
    crate::with_tree(state, |t| {
        let (_, spec) = find_in_tree(t, &specs)
            .into_iter()
            .find(|&(i, _)| i == id)
            .ok_or_else(|| "not a disk image".to_string())?;
        Ok((t.path_of(id), spec.clone()))
    })
}

/// Disk images of container and VM tools in the open scan. Runs nothing.
#[tauri::command(async)]
pub fn vm_images(app: AppHandle, state: State<'_, AppState>) -> CmdResult<Vec<ImageInfo>> {
    let specs = specs(&home(&app)?);
    crate::with_tree(&state, |t| {
        Ok(find_in_tree(t, &specs)
            .into_iter()
            .map(|(id, spec)| ImageInfo {
                id,
                path: t.path_of(id).display().to_string(),
                tool: spec.tool,
                size: t.fair_size(id),
            })
            .collect())
    })
}

/// What the disk image `id` holds, asked from its tool (only when it already
/// runs). A recent answer is reused unless `force`.
#[tauri::command]
pub async fn vm_breakdown(
    app: AppHandle,
    state: State<'_, AppState>,
    id: NodeId,
    force: bool,
) -> CmdResult<Arc<Breakdown>> {
    let (path, spec) = spec_of(&state, &home(&app)?, id)?;
    if !force {
        if let Some(bd) = state.vm.fresh(&path) {
            return Ok(bd);
        }
    }
    let bd = tauri::async_runtime::spawn_blocking(move || probe(&spec, &System))
        .await
        .map_err(|e| e.to_string())?;
    Ok(state.vm.store(path, bd))
}

#[derive(Serialize)]
pub struct ActionReport {
    /// What the tool reports to have freed (inside the image).
    reclaimed: Option<u64>,
    /// The image's breakdown asked again afterwards.
    breakdown: Arc<Breakdown>,
}

/// Runs one of the fixed cleanups ([`Action`]) on the image's own engine.
/// The UI calls this only after the user confirmed a dialog that lists what
/// it removes.
#[tauri::command]
pub async fn vm_action(
    app: AppHandle,
    state: State<'_, AppState>,
    id: NodeId,
    action: String,
) -> CmdResult<ActionReport> {
    let action = Action::from_id(&action).ok_or("unknown action")?;
    let (path, spec) = spec_of(&state, &home(&app)?, id)?;
    if state.vm.acting.swap(true, Ordering::SeqCst) {
        return Err("busy".into());
    }
    let ran = {
        let spec = spec.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let ran = run_action(&spec, action, &System);
            let bd = probe(&spec, &System);
            (ran, bd)
        })
        .await
    };
    state.vm.acting.store(false, Ordering::SeqCst);
    let (ran, bd) = ran.map_err(|e| e.to_string())?;
    let breakdown = state.vm.store(path.clone(), bd);
    let reclaimed = ran?;
    // The tool gives the freed blocks back to the disk by itself, a little
    // later: have the open scan read the image's folder again now and once
    // more after a while.
    if let Some(dir) = path.parent() {
        crate::live::recheck(&app, dir.to_path_buf(), Duration::from_secs(30));
    }
    Ok(ActionReport {
        reclaimed,
        breakdown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    // Synthetic samples in the formats the CLIs print (docker 28/29,
    // OrbStack 2.x); no real names.
    const DF: &str = r#"{"Active":"2","Reclaimable":"1.2GB (40%)","Size":"3GB","TotalCount":"3","Type":"Images"}
{"Active":"1","Reclaimable":"50MB (83%)","Size":"60MB","TotalCount":"2","Type":"Containers"}
{"Active":"1","Reclaimable":"2.5GB (71%)","Size":"3.5GB","TotalCount":"3","Type":"Local Volumes"}
{"Active":"0","Reclaimable":"800MB","Size":"800MB","TotalCount":"2","Type":"Build Cache"}
"#;

    const DF_V: &str = r#"{"Images":[
{"Containers":"1","CreatedAt":"2026-01-01 10:00:00 +0100 CET","CreatedSince":"2 days ago","Digest":"\u003cnone\u003e","ID":"sha256:aaaaaaaaaaaa1111","Repository":"example/web","SharedSize":"500MB","Size":"1.3GB","Tag":"latest","UniqueSize":"800MB"},
{"Containers":"1","CreatedAt":"2026-01-01 10:00:00 +0100 CET","CreatedSince":"2 days ago","Digest":"\u003cnone\u003e","ID":"sha256:bbbbbbbbbbbb2222","Repository":"example/db","SharedSize":"500MB","Size":"1GB","Tag":"16","UniqueSize":"500MB"},
{"Containers":"0","CreatedAt":"2026-01-01 10:00:00 +0100 CET","CreatedSince":"5 weeks ago","Digest":"\u003cnone\u003e","ID":"sha256:cccccccccccc3333","Repository":"\u003cnone\u003e","SharedSize":"0B","Size":"1.2GB","Tag":"\u003cnone\u003e","UniqueSize":"1.2GB"}],
"Containers":[
{"Command":"\"run\"","CreatedAt":"x","ID":"1111","Image":"example/web","Labels":"","LocalVolumes":"1","Mounts":"data","Names":"web-1","Networks":"bridge","Platform":null,"Ports":"","RunningFor":"2 days ago","Size":"10MB","State":"running","Status":"Up 2 days"},
{"Command":"\"run\"","CreatedAt":"x","ID":"2222","Image":"example/db","Labels":"","LocalVolumes":"0","Mounts":"","Names":"old-job","Networks":"bridge","Platform":null,"Ports":"","RunningFor":"3 weeks ago","Size":"50MB","State":"exited","Status":"Exited (0) 3 weeks ago"}],
"Volumes":[
{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"","Links":"1","Mountpoint":"/var/lib/docker/volumes/data/_data","Name":"data","Scope":"local","Size":"1GB","Status":"N/A"},
{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"","Links":"0","Mountpoint":"/x","Name":"old-cache","Scope":"local","Size":"2GB","Status":"N/A"},
{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"","Links":"0","Mountpoint":"/y","Name":"0123456789abcdef","Scope":"local","Size":"500MB","Status":"N/A"}],
"BuildCache":[
{"CacheType":"regular","CreatedSince":"3 days ago","Description":"[build 2/4] RUN make","ID":"k1","InUse":"false","LastUsedSince":"3 days ago","Shared":"false","Size":"600MB","UsageCount":"1"},
{"CacheType":"source.local","CreatedSince":"3 days ago","Description":"","ID":"k2abcdefghijklmn","InUse":"false","LastUsedSince":"3 days ago","Shared":"false","Size":"200MB","UsageCount":"1"}]}"#;

    const ORB_LIST: &str = r#"[{"id":"01ABC","name":"dev-box","image":{"distro":"ubuntu","version":"noble","arch":"arm64","variant":"default"},"config":{"isolated":false,"default_username":"user"},"builtin":false,"state":"running"},
{"id":"01DEF","name":"bench","image":{"distro":"debian","version":"bookworm","arch":"arm64","variant":"default"},"config":{"isolated":false,"default_username":"user"},"builtin":false,"state":"stopped"},
{"id":"01GHI","name":"$(rm -rf ~)","image":{},"config":{},"builtin":false,"state":"stopped"}]"#;

    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;

    #[test]
    fn sizes_parse_like_docker_prints_them() {
        assert_eq!(parse_size("743MB"), Some(743 * MB));
        assert_eq!(parse_size("12.3kB"), Some(12_300));
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("3.171GB"), Some(3_171_000_000));
        assert_eq!(parse_size("689.1MB (11%)"), Some(689_100_000));
        assert_eq!(parse_size("1.5 GiB"), Some(1_610_612_736));
        assert_eq!(parse_size("N/A"), None);
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("12 parsecs"), None);
        assert_eq!(
            parse_reclaimed("Deleted Volumes:\nx\n\nTotal reclaimed space: 2.5GB\n"),
            Some(2_500_000_000)
        );
        assert_eq!(
            parse_reclaimed("ID\tRECLAIMABLE\nk1\t600MB\nTotal:\t800MB\n"),
            Some(800 * MB)
        );
        assert_eq!(parse_reclaimed("nothing"), None);
    }

    #[test]
    fn docker_df_parses_into_parts_and_cleanups() {
        let totals = parse_df_totals(DF).unwrap();
        assert_eq!(totals.images, Some((3 * GB, 1_200 * MB)));
        assert_eq!(totals.volumes, Some((3_500 * MB, 2_500 * MB)));
        let v = parse_df_verbose(DF_V).unwrap();
        assert_eq!(v.images.len(), 3);
        assert_eq!(v.images[0].name, "example/web:latest");
        assert_eq!(v.images[2].name, "cccccccccccc"); // untagged: short id
        assert!(!v.containers[1].running);
        assert_eq!(v.volumes[1].links, Some(0));
        assert_eq!(v.cache[1].name, "source.local k2abcdefghij");

        let (groups, offers) = docker_parts(Some(&totals), Some(&v));
        let g = |k: &str| groups.iter().find(|g| g.key == k).unwrap();
        assert_eq!(g("volumes").size, 3_500 * MB);
        // Unique sizes plus the layers images share add up to docker's total.
        assert_eq!(g("images").size, 3 * GB);
        assert!(g("images")
            .items
            .iter()
            .any(|i| i.key == "shared_layers" && i.size == 500 * MB));
        assert_eq!(g("containers").size, 60 * MB);
        assert_eq!(g("build_cache").size, 800 * MB);

        let o = |a: Action| offers.iter().find(|o| o.action == a).unwrap();
        let vols = o(Action::VolumePrune);
        assert_eq!((vols.count, vols.frees), (2, 2_500 * MB));
        assert_eq!(vols.names, vec!["old-cache", "0123456789abcdef"]);
        let imgs = o(Action::ImagePrune);
        assert_eq!((imgs.count, imgs.frees), (1, 1_200 * MB));
        let ctrs = o(Action::ContainerPrune);
        assert_eq!(
            (ctrs.count, ctrs.frees, ctrs.names.clone()),
            (1, 50 * MB, vec!["old-job".to_string()])
        );
        assert_eq!(o(Action::BuilderPrune).frees, 800 * MB);
    }

    #[test]
    fn garbage_output_means_no_breakdown() {
        assert_eq!(parse_df_totals("Error: cannot connect"), None);
        assert_eq!(parse_df_verbose("TYPE  TOTAL\nImages 3"), None);
        assert_eq!(parse_df_verbose("[1,2]"), None);
        assert_eq!(parse_orb_list("not json"), None);
        assert_eq!(parse_orb_info_size("{}"), None);
        // A verbose output with odd fields still parses what it can.
        let v = parse_df_verbose(
            r#"{"Images":[{"Size":"N/A"}],"Volumes":[{"Name":"v","Size":"N/A","Links":"N/A"}]}"#,
        )
        .unwrap();
        assert!(v.images.is_empty());
        assert_eq!(v.volumes[0].links, None);
        let (_, offers) = docker_parts(None, Some(&v));
        assert!(
            offers.is_empty(),
            "volumes of unknown use are never offered"
        );
    }

    #[test]
    fn orbstack_output_parses() {
        let list = parse_orb_list(ORB_LIST).unwrap();
        assert_eq!(list[0], ("dev-box".to_string(), "running".to_string()));
        assert_eq!(list.len(), 3);
        assert_eq!(
            parse_orb_info_size(r#"{"record":{"name":"dev-box"},"disk_size":4500000000}"#),
            Some(4_500_000_000)
        );
        assert!(parse_orb_status("Running\n"));
        assert!(!parse_orb_status("Stopped\n"));
        assert!(!parse_orb_status(""));
        assert!(!plain_name("$(rm -rf ~)"));
        assert!(!plain_name("--force"));
        assert!(plain_name("dev-box.2"));
    }

    #[test]
    fn only_the_fixed_actions_exist() {
        for a in Action::ALL {
            assert_eq!(Action::from_id(a.id()), Some(a));
            assert_eq!(a.args()[a.args().len() - 1], "--force");
            assert!(a.command().starts_with("docker "));
        }
        for bad in [
            "",
            "rm",
            "volume_prune; rm -rf /",
            "VOLUME_PRUNE",
            "system_prune",
            "delete_machine",
            " volume_prune",
        ] {
            assert_eq!(Action::from_id(bad), None, "{bad}");
        }
        // The UI's JSON id maps to the same names.
        let a: Action = serde_json::from_str("\"builder_prune\"").unwrap();
        assert_eq!(a, Action::BuilderPrune);
    }

    /// Records what would run.
    struct Fake {
        listening: Vec<Endpoint>,
        calls: StdMutex<Vec<String>>,
        status: &'static str,
    }

    impl Runner for Fake {
        fn run(
            &self,
            bin: &Path,
            args: &[&str],
            env: &[(&str, String)],
            _: Duration,
        ) -> Result<String, String> {
            let host = env
                .iter()
                .find(|(k, _)| *k == "DOCKER_HOST")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            let line = format!(
                "{} {} {}",
                bin.file_name().unwrap().to_string_lossy(),
                args.join(" "),
                host
            );
            self.calls.lock().unwrap().push(line.trim().to_string());
            match args {
                ["status"] => Ok(self.status.into()),
                ["system", "df", "--format", "json"] => Ok(DF.into()),
                ["system", "df", "-v", "--format", "json"] => Ok(DF_V.into()),
                ["list", ..] => Ok(ORB_LIST.into()),
                ["info", name, ..] => Ok(format!(
                    r#"{{"record":{{"name":"{name}"}},"disk_size":{}}}"#,
                    if *name == "dev-box" { 4 * GB } else { 2 * GB }
                )),
                ["volume", "prune", ..] => {
                    Ok("Deleted Volumes:\nold-cache\n\nTotal reclaimed space: 2.5GB\n".into())
                }
                _ => Err("unexpected".into()),
            }
        }
        fn connects(&self, e: &Endpoint) -> bool {
            self.listening.contains(e)
        }
    }

    fn exe(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    fn orb_spec(dir: &Path, with_bins: bool) -> Spec {
        let (docker, orbctl) = if with_bins {
            (exe(dir, "docker"), exe(dir, "orbctl"))
        } else {
            (dir.join("docker"), dir.join("orbctl"))
        };
        Spec {
            tool: Tool::OrbStack,
            files: Files::Exact(vec![dir.join("data.img.raw")]),
            engines: vec![Endpoint::Unix(dir.join("docker.sock"))],
            docker_bins: vec![PathBuf::from("relative/docker"), docker],
            orb: Some(Orb {
                bins: vec![orbctl],
                control: Endpoint::Unix(dir.join("vmcontrol.sock")),
            }),
            unless: None,
        }
    }

    fn fake(listening: Vec<Endpoint>, status: &'static str) -> Fake {
        Fake {
            listening,
            calls: StdMutex::new(Vec::new()),
            status,
        }
    }

    #[test]
    fn missing_cli_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // A folder named like the CLI and a file without execute bit do not count.
        std::fs::create_dir(dir.path().join("docker")).unwrap();
        #[cfg(unix)]
        std::fs::write(dir.path().join("orbctl"), b"x").unwrap();
        assert_eq!(
            find_bin(&[dir.path().join("docker"), PathBuf::from("docker")]),
            None
        );
        #[cfg(unix)]
        assert_eq!(find_bin(&[dir.path().join("orbctl")]), None);
        let spec = orb_spec(dir.path(), false);
        let runner = fake(
            vec![
                Endpoint::Unix(dir.path().join("vmcontrol.sock")),
                Endpoint::Unix(dir.path().join("docker.sock")),
            ],
            "Running",
        );
        let bd = probe(&spec, &runner);
        assert_eq!(bd.status, Status::NotInstalled);
        assert!(runner.calls.lock().unwrap().is_empty());
        assert_eq!(
            run_action(&spec, Action::VolumePrune, &runner),
            Err("not_installed".into())
        );
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stopped_tool_is_never_asked() {
        let dir = tempfile::tempdir().unwrap();
        let spec = orb_spec(dir.path(), true);
        let control = Endpoint::Unix(dir.path().join("vmcontrol.sock"));
        let sock = Endpoint::Unix(dir.path().join("docker.sock"));

        // OrbStack not running: not even `orbctl status` runs.
        let runner = fake(vec![sock.clone()], "Running");
        assert_eq!(probe(&spec, &runner).status, Status::Stopped);
        assert!(runner.calls.lock().unwrap().is_empty());
        assert_eq!(
            run_action(&spec, Action::ImagePrune, &runner),
            Err("not_running".into())
        );
        assert!(runner.calls.lock().unwrap().is_empty());

        // Its control socket answers but it says it is stopped: only status ran.
        let runner = fake(vec![control.clone(), sock.clone()], "Stopped");
        assert_eq!(probe(&spec, &runner).status, Status::Stopped);
        assert_eq!(*runner.calls.lock().unwrap(), vec!["orbctl status"]);

        // Running, but the docker engine's socket is closed: no docker call.
        let runner = fake(vec![control.clone()], "Running");
        assert_eq!(probe(&spec, &runner).status, Status::Stopped);
        assert_eq!(*runner.calls.lock().unwrap(), vec!["orbctl status"]);

        // Other tools: the engine socket alone decides.
        let mut dd = spec.clone();
        dd.tool = Tool::DockerDesktop;
        dd.orb = None;
        let runner = fake(vec![control], "Running");
        assert_eq!(probe(&dd, &runner).status, Status::Stopped);
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_running_tool_is_asked_on_its_own_socket() {
        let dir = tempfile::tempdir().unwrap();
        let spec = orb_spec(dir.path(), true);
        let sock = Endpoint::Unix(dir.path().join("docker.sock"));
        let runner = fake(
            vec![
                Endpoint::Unix(dir.path().join("vmcontrol.sock")),
                sock.clone(),
            ],
            "Running",
        );
        let bd = probe(&spec, &runner);
        assert_eq!(bd.status, Status::Ok);
        let calls = runner.calls.lock().unwrap().clone();
        let host = sock.docker_host();
        assert!(
            calls
                .iter()
                .filter(|c| c.starts_with("docker"))
                .all(|c| c.ends_with(&host)),
            "{calls:?}"
        );
        // The machine with an unsafe name is listed by orbctl but never passed to it.
        assert!(!calls.iter().any(|c| c.contains("rm -rf")), "{calls:?}");
        let machines = bd.groups.iter().find(|g| g.key == "machines").unwrap();
        assert_eq!(machines.size, 6 * GB);
        assert_eq!(
            machines.items[0].command.as_deref(),
            Some("orb delete dev-box")
        );
        assert!(bd
            .offers
            .iter()
            .all(|o| Action::from_id(o.action.id()).is_some()));

        // A cleanup runs the fixed arguments on the same socket.
        runner.calls.lock().unwrap().clear();
        assert_eq!(
            run_action(&spec, Action::VolumePrune, &runner),
            Ok(Some(2_500 * MB))
        );
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(
            calls.last().unwrap(),
            &format!("docker volume prune --all --force {host}")
        );
    }

    fn sample() -> Breakdown {
        let mut bd = Breakdown::empty(Tool::OrbStack, Status::Ok);
        let (groups, offers) = docker_parts(
            parse_df_totals(DF).as_ref(),
            parse_df_verbose(DF_V).as_ref(),
        );
        bd.groups = groups;
        bd.offers = offers;
        bd
    }

    fn sum_children(v: &ViewNode) -> u64 {
        v.children.iter().map(|c| c.size).sum()
    }

    #[test]
    fn parts_add_up_to_the_image_size() {
        let bd = sample();
        let reported: u64 = bd.groups.iter().map(|g| g.size).sum();
        for size in [
            reported * 3,
            reported + 1,
            reported,
            reported - 1,
            reported / 2,
            7,
            0,
        ] {
            let f = fit(size, &bd.groups);
            let used: u64 = f.groups.iter().map(|g| g.0).sum();
            assert_eq!(used + f.rest, size, "size {size}");
            assert_eq!(f.scaled, reported > size);
            for (g, items) in &f.groups {
                assert_eq!(*g, items.iter().sum::<u64>());
            }

            let mut v = part_node("data.img.raw".into(), size, 1, PartInfo::default());
            v.id = 5;
            v.kind = "file";
            attach(&mut v, &bd, 2, 1, usize::MAX);
            assert_eq!(sum_children(&v), size, "size {size}");
            for g in &v.children {
                if !g.children.is_empty() {
                    assert_eq!(sum_children(g), g.size);
                }
            }
        }
    }

    #[test]
    fn small_items_merge_and_status_marks_without_parts() {
        let bd = sample();
        let mut v = part_node("img".into(), 10 * GB, 1, PartInfo::default());
        v.kind = "file";
        attach(&mut v, &bd, 2, 700 * MB, usize::MAX);
        let vols = v
            .children
            .iter()
            .find(|c| c.part.as_ref().unwrap().key == "volumes")
            .unwrap();
        // 2 GB and 1 GB volumes stay, the 500 MB one is merged.
        assert_eq!(vols.children.len(), 3);
        assert_eq!(vols.children[2].kind, "group");
        assert_eq!(sum_children(vols), vols.size);
        let rest = v
            .children
            .iter()
            .find(|c| c.part.as_ref().unwrap().key == "system")
            .unwrap();
        assert_eq!(rest.size, 10 * GB - (3_500 + 3_000 + 60 + 800) * MB);

        let stopped = Breakdown::empty(Tool::DockerDesktop, Status::Stopped);
        let mut v = part_node("Docker.raw".into(), GB, 1, PartInfo::default());
        attach(&mut v, &stopped, 2, 1, usize::MAX);
        assert!(v.children.is_empty() && !v.has_children);
        let p = v.part.unwrap();
        assert_eq!(
            (p.key, p.tool, p.status),
            ("image", Some("docker_desktop"), Some("stopped"))
        );
    }

    /// Asks the tools on this computer, read-only (`docker system df`,
    /// `orbctl status/list/info`), when they run. Prints counts and sizes.
    /// `cargo test -p twodrivescan probe_this_computer -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe_this_computer() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        for spec in specs(&home) {
            let bd = probe(&spec, &System);
            println!("{:?}: {:?} {:?}", spec.tool, bd.status, bd.error);
            for g in &bd.groups {
                println!("  {} {} items, {} bytes", g.key, g.items.len(), g.size);
            }
            for o in &bd.offers {
                println!("  offer {} x{} frees {}", o.command, o.count, o.frees);
            }
        }
    }

    #[test]
    fn images_are_found_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let specs = specs_for("macos", home, &home.join("tmp"), &|_| None);
        let put = |rel: &str| {
            let p = home.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"data").unwrap();
        };
        put("Library/Group Containers/HUAQ24HBR6.dev.orbstack/data/data.img.raw");
        put("Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw");
        put(".colima/_lima/colima/diffdisk");
        put(".colima/_lima/_disks/colima/datadisk");
        put(".local/share/containers/podman/machine/applehv/podman-machine-default-arm64.raw");
        put(".local/share/containers/podman/machine/applehv/notes.txt");
        put("Library/Group Containers/HUAQ24HBR6.dev.orbstack/data/swap.img");
        let tree = scan_core::scan(home, &Default::default(), &scan_core::Progress::new()).unwrap();
        let found: Vec<(String, Tool)> = find_in_tree(&tree, &specs)
            .into_iter()
            .map(|(id, s)| (tree.get(id).unwrap().name.to_string(), s.tool))
            .collect();
        assert_eq!(
            found,
            vec![
                ("data.img.raw".to_string(), Tool::OrbStack),
                ("Docker.raw".to_string(), Tool::DockerDesktop),
                ("datadisk".to_string(), Tool::Colima),
                ("podman-machine-default-arm64.raw".to_string(), Tool::Podman),
            ],
            "Colima's VM disk is not a second image when the data disk exists"
        );
        // Every OS has its list; binaries are absolute paths.
        for os in ["macos", "linux", "windows"] {
            let list = specs_for(os, home, home, &|_| None);
            assert!(!list.is_empty());
            assert!(list.iter().all(|s| s
                .docker_bins
                .iter()
                .all(|b| b.is_absolute() || os == "windows")));
        }
    }
}
