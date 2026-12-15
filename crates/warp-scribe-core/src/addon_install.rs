//! User-local fcitx5 addon installation and loader setup (T15).
//!
//! The T03 route (docs/adr/0001-fcitx5-addon-load.md) installs only
//! user-owned files:
//!
//! * the addon library and conf into the suite payload directory
//!   `$XDG_DATA_HOME/warp-scribe/fcitx5/`;
//! * the addon `.conf` into `$XDG_DATA_HOME/fcitx5/addon/`;
//! * a systemd user drop-in for the unit discovered from the running fcitx5
//!   process (`/proc/<pid>/cgroup` plus `systemctl --user show`) that adds the
//!   payload directory to `FCITX_ADDON_DIRS` while preserving existing entries
//!   and the system addon directory in the value.
//!
//! The app never writes root-owned system directories and never restarts
//! fcitx5: it runs `systemctl --user daemon-reload` after changing the drop-in
//! and reports that fcitx5 needs an owner restart. If no user-owned systemd
//! unit owns fcitx5, nothing is guessed or written for the loader; the exact
//! manual environment step and the explicit admin fallback are reported
//! instead. The old `/scribe` addon is never touched.
//!
//! Everything is plan/apply with injectable [`SystemProbe`], so tests run
//! under a scratch HOME/XDG with a fake process/unit environment and no real
//! fcitx5 or systemd writes. Payload lookup order is exact:
//! `WARP_SCRIBE_ADDON_DIR`, `$XDG_DATA_HOME/warp-scribe/fcitx5`, then
//! `<exe-dir>/../share/warp-scribe/fcitx5`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::fcitx::{ADDON_CONF, ADDON_LIBRARY};
use crate::paths::Env;

pub use crate::fcitx::{ADDON_CONF as PAYLOAD_CONF, ADDON_LIBRARY as PAYLOAD_LIBRARY};

/// The environment override for an explicit payload directory.
pub const ADDON_DIR_ENV: &str = "WARP_SCRIBE_ADDON_DIR";
/// The systemd user drop-in's file name and managed marker.
pub const DROP_IN_FILE_NAME: &str = "10-warp-scribe-addon.conf";
pub const DROP_IN_MARKER: &str = "# Managed by Warp Scribe";
/// The default compiled-in fcitx5 addon library directory. It is only a
/// fallback: the installer prefers the directory derived from the running
/// process's loaded addon libraries and preserves any existing entries.
pub const DEFAULT_SYSTEM_ADDON_DIR: &str = "/usr/lib/fcitx5";
/// The system fcitx5 addon `.conf` directory, used only in the printed admin
/// fallback instructions (never written by the app).
pub const SYSTEM_ADDON_CONF_DIR: &str = "/usr/share/fcitx5/addon";
/// The old addon's file names, kept here as a coexistence fact only.
pub const OLD_ADDON_LIBRARY: &str = "libscribe_commit.so";
pub const OLD_ADDON_CONF: &str = "scribe_commit.conf";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AddonInstallError {
    #[error("cannot determine the home directory: {0}")]
    NoHome(String),
    #[error("no usable fcitx5 addon payload was found: {0}")]
    MissingPayload(String),
    #[error("cannot read {path}: {message}")]
    Read { path: String, message: String },
    #[error("cannot write {path}: {message}")]
    Write { path: String, message: String },
}

/// One payload directory's check result, for named diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadCheck {
    pub source: PayloadSource,
    pub dir: PathBuf,
    pub missing: Vec<String>,
}

/// Where the payload was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadSource {
    Env,
    DataHome,
    Extracted,
}

impl PayloadSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Env => ADDON_DIR_ENV,
            Self::DataHome => "$XDG_DATA_HOME/warp-scribe/fcitx5",
            Self::Extracted => "<exe-dir>/../share/warp-scribe/fcitx5",
        }
    }
}

impl std::fmt::Display for PayloadSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A complete payload directory: both the library and the addon `.conf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonPayload {
    pub dir: PathBuf,
    pub library: PathBuf,
    pub conf: PathBuf,
    pub source: PayloadSource,
}

impl AddonPayload {
    fn check(dir: PathBuf, source: PayloadSource) -> Result<Self, PayloadCheck> {
        let library = dir.join(ADDON_LIBRARY);
        let conf = dir.join(ADDON_CONF);
        let mut missing = Vec::new();
        if !library.is_file() {
            missing.push(ADDON_LIBRARY.to_string());
        }
        if !conf.is_file() {
            missing.push(ADDON_CONF.to_string());
        }
        if missing.is_empty() {
            Ok(Self {
                dir,
                library,
                conf,
                source,
            })
        } else {
            Err(PayloadCheck {
                source,
                dir,
                missing,
            })
        }
    }
}

/// The user-owned target paths and the system fallback constants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonPaths {
    pub home: PathBuf,
    pub data_home: PathBuf,
    pub config_home: PathBuf,
    /// `$XDG_DATA_HOME/warp-scribe/fcitx5` — the suite install payload dir.
    pub payload_dir: PathBuf,
    /// `$XDG_DATA_HOME/fcitx5/addon`.
    pub fcitx_addon_dir: PathBuf,
    /// `$XDG_DATA_HOME/warp-scribe/fcitx5/libwarp_scribe_commit.so`.
    pub installed_library: PathBuf,
    /// `$XDG_DATA_HOME/warp-scribe/fcitx5/warp_scribe_commit.conf`.
    pub installed_conf: PathBuf,
    /// `$XDG_DATA_HOME/fcitx5/addon/warp_scribe_commit.conf`.
    pub addon_conf: PathBuf,
}

impl AddonPaths {
    pub fn discover(env: &Env) -> Result<Self, AddonInstallError> {
        let home = env
            .get("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| AddonInstallError::NoHome("HOME is not set".to_string()))?;
        let data_home = xdg_dir(env, "XDG_DATA_HOME", &home.join(".local/share"));
        let config_home = xdg_dir(env, "XDG_CONFIG_HOME", &home.join(".config"));
        let payload_dir = data_home.join("warp-scribe/fcitx5");
        let fcitx_addon_dir = data_home.join("fcitx5/addon");
        Ok(Self {
            installed_library: payload_dir.join(ADDON_LIBRARY),
            installed_conf: payload_dir.join(ADDON_CONF),
            addon_conf: fcitx_addon_dir.join(ADDON_CONF),
            home,
            data_home,
            config_home,
            payload_dir,
            fcitx_addon_dir,
        })
    }
}

fn xdg_dir(env: &Env, key: &str, fallback: &Path) -> PathBuf {
    match env.get(key).filter(|value| !value.is_empty()) {
        Some(value) if Path::new(value).is_absolute() => PathBuf::from(value),
        _ => fallback.to_path_buf(),
    }
}

// ---------------------------------------------------------------------------
// Payload lookup
// ---------------------------------------------------------------------------

fn payload_checks(env: &Env, exe_dir: Option<&Path>) -> Vec<(PathBuf, PayloadSource)> {
    if let Some(dir) = env.get(ADDON_DIR_ENV).filter(|value| !value.is_empty()) {
        // An explicit override is authoritative: never silently fall back.
        return vec![(PathBuf::from(dir), PayloadSource::Env)];
    }
    let mut candidates = Vec::new();
    let data_home = xdg_dir(
        env,
        "XDG_DATA_HOME",
        &env.get("HOME")
            .filter(|value| !value.is_empty())
            .map(|home| Path::new(home).join(".local/share"))
            .unwrap_or_else(|| PathBuf::from(".local/share")),
    );
    candidates.push((
        data_home.join("warp-scribe/fcitx5"),
        PayloadSource::DataHome,
    ));
    let extracted = match exe_dir {
        Some(dir) => Some(dir.to_path_buf()),
        None => std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf)),
    };
    if let Some(dir) = extracted {
        let bundle = dir
            .parent()
            .map(|parent| parent.join("share/warp-scribe/fcitx5"))
            .unwrap_or_else(|| dir.join("../share/warp-scribe/fcitx5"));
        candidates.push((bundle, PayloadSource::Extracted));
    }
    candidates
}

/// Locate the addon payload in the exact documented order. A candidate counts
/// only when it holds both [`ADDON_LIBRARY`] and [`ADDON_CONF`]. If none does,
/// the error names every candidate checked and the missing file(s); a set
/// `WARP_SCRIBE_ADDON_DIR` never silently falls through to another candidate.
pub fn locate_payload(
    env: &Env,
    exe_dir: Option<&Path>,
) -> Result<AddonPayload, AddonInstallError> {
    let candidates = payload_checks(env, exe_dir);
    let mut seen = Vec::new();
    let mut problems: Vec<PayloadCheck> = Vec::new();
    for (dir, source) in candidates {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        match AddonPayload::check(dir, source) {
            Ok(payload) => return Ok(payload),
            Err(problem) => problems.push(problem),
        }
    }
    let details: Vec<String> = problems
        .iter()
        .map(|problem| {
            format!(
                "{} ({}): missing {}",
                problem.dir.display(),
                problem.source,
                problem.missing.join(", ")
            )
        })
        .collect();
    let message = if env
        .get(ADDON_DIR_ENV)
        .is_some_and(|value| !value.is_empty())
    {
        format!(
            "{} is set but incomplete; no fallback is used: {}",
            ADDON_DIR_ENV,
            details.join("; ")
        )
    } else {
        format!("checked {}", details.join("; "))
    };
    Err(AddonInstallError::MissingPayload(message))
}

// ---------------------------------------------------------------------------
// Loader route discovery
// ---------------------------------------------------------------------------

/// What `systemctl --user show` reported for the fcitx5 unit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitInfo {
    pub id: String,
    pub main_pid: Option<u32>,
    pub fragment_path: Option<String>,
    pub drop_in_paths: Vec<PathBuf>,
    pub restart: Option<String>,
}

/// The system facts the installer reads. Production uses [`HostProbe`];
/// tests use a fake unit/process environment and never touch fcitx5 or
/// systemd. None of these methods writes user state except
/// [`SystemProbe::daemon_reload`], which only runs `systemctl --user
/// daemon-reload`.
pub trait SystemProbe {
    /// The user's running fcitx5 PID (`pgrep`/`/proc` equivalent).
    fn fcitx5_pid(&self) -> Option<u32>;
    /// The raw `/proc/<pid>/cgroup` text.
    fn cgroup(&self, pid: u32) -> Option<String>;
    /// `systemctl --user show -p Id -p MainPID -p FragmentPath -p DropInPaths
    /// -p Restart <unit>`, parsed. `None` when the unit cannot be shown.
    fn unit_info(&self, unit: &str) -> Option<UnitInfo>;
    /// One `KEY=VALUE` from `/proc/<pid>/environ`.
    fn process_env(&self, pid: u32, name: &str) -> Option<String>;
    /// The raw `/proc/<pid>/maps` text (for derived addon dirs and whether
    /// our library is loaded).
    fn process_maps(&self, pid: u32) -> Option<String>;
    /// Run `systemctl --user daemon-reload` (never a restart).
    fn daemon_reload(&self) -> Result<(), String>;
}

/// The systemd user route T03 proved, or why it is unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LoaderRoute {
    SystemdUser {
        unit: String,
        pid: u32,
        fragment_path: Option<String>,
        drop_in_paths: Vec<PathBuf>,
    },
    Unavailable {
        reason: String,
    },
}

impl LoaderRoute {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::SystemdUser { .. })
    }

    pub fn unit(&self) -> Option<&str> {
        match self {
            Self::SystemdUser { unit, .. } => Some(unit),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::SystemdUser { pid, .. } => Some(*pid),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason } => Some(reason),
            Self::SystemdUser { .. } => None,
        }
    }

    /// The user-owned drop-in path for the discovered unit
    /// (`$XDG_CONFIG_HOME/systemd/user/<unit>.service.d/10-warp-scribe-addon.conf`).
    pub fn drop_in_path(&self, paths: &AddonPaths) -> Option<PathBuf> {
        self.unit().map(|unit| {
            paths
                .config_home
                .join("systemd/user")
                .join(format!("{unit}.d"))
                .join(DROP_IN_FILE_NAME)
        })
    }
}

/// Parse the trailing `*.service` unit from `/proc/<pid>/cgroup`.
pub fn parse_cgroup_unit(cgroup: &str) -> Option<String> {
    for line in cgroup.lines() {
        let path = line.trim();
        if path.is_empty() {
            continue;
        }
        let Some(component) = path.rsplit('/').next() else {
            continue;
        };
        let component = component.trim();
        if component.ends_with(".service")
            && component.len() > ".service".len()
            && !component.contains(char::is_whitespace)
        {
            return Some(component.to_string());
        }
    }
    None
}

/// Parse one `KEY=VALUE` out of `/proc/<pid>/environ` bytes.
pub fn parse_environ_value(environ: &[u8], name: &str) -> Option<String> {
    for entry in environ.split(|byte| *byte == 0) {
        let Some(eq) = entry.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        if &entry[..eq] == name.as_bytes() {
            return Some(String::from_utf8_lossy(&entry[eq + 1..]).into_owned());
        }
    }
    None
}

/// Parse `systemctl --user show -p ...` output.
pub fn parse_unit_show(text: &str) -> UnitInfo {
    let mut info = UnitInfo::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Id" => info.id = value.to_string(),
            "MainPID" => info.main_pid = value.parse::<u32>().ok(),
            "FragmentPath" => {
                info.fragment_path = (!value.is_empty()).then(|| value.to_string());
            }
            "DropInPaths" => {
                info.drop_in_paths = value
                    .split_whitespace()
                    .map(PathBuf::from)
                    .collect::<Vec<_>>();
            }
            "Restart" => {
                info.restart = (!value.is_empty()).then(|| value.to_string());
            }
            _ => {}
        }
    }
    info
}

/// Discover the running fcitx5 process's systemd user unit. Never guesses a
/// unit name: when `/proc/<pid>/cgroup` is not a `.service`, or `systemctl
/// --user show` does not confirm the PID as `MainPID`, the route is
/// `Unavailable` and the caller reports the manual/admin fallback instead.
pub fn discover_route(probe: &dyn SystemProbe) -> LoaderRoute {
    let Some(pid) = probe.fcitx5_pid() else {
        return LoaderRoute::Unavailable {
            reason: "no running fcitx5 process was found".to_string(),
        };
    };
    let Some(cgroup) = probe.cgroup(pid) else {
        return LoaderRoute::Unavailable {
            reason: format!("cannot read /proc/{pid}/cgroup"),
        };
    };
    let Some(unit) = parse_cgroup_unit(&cgroup) else {
        return LoaderRoute::Unavailable {
            reason: format!(
                "fcitx5 process {pid} is not running inside a systemd user .service unit"
            ),
        };
    };
    let Some(info) = probe.unit_info(&unit) else {
        return LoaderRoute::Unavailable {
            reason: format!("`systemctl --user show {unit}` did not report the unit"),
        };
    };
    if info.id != unit {
        return LoaderRoute::Unavailable {
            reason: format!(
                "`systemctl --user show` reported unit `{}` instead of `{unit}`",
                info.id
            ),
        };
    }
    if info.main_pid != Some(pid) {
        return LoaderRoute::Unavailable {
            reason: format!(
                "systemd unit `{unit}` MainPID {} does not match running fcitx5 pid {pid}",
                info.main_pid
                    .map(|main| main.to_string())
                    .unwrap_or_else(|| "none".to_string())
            ),
        };
    }
    LoaderRoute::SystemdUser {
        unit,
        pid,
        fragment_path: info.fragment_path,
        drop_in_paths: info.drop_in_paths,
    }
}

/// The production probe: `/proc` for the process facts and `systemctl --user`
/// for the unit facts and the reload. It never restarts fcitx5.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostProbe;

impl SystemProbe for HostProbe {
    fn fcitx5_pid(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let self_uid = fs::metadata("/proc/self").ok()?.uid();
            let mut pids: Vec<u32> = fs::read_dir("/proc")
                .ok()?
                .filter_map(|entry| {
                    let entry = entry.ok()?;
                    let pid: u32 = entry.file_name().to_string_lossy().parse().ok()?;
                    let comm = fs::read_to_string(entry.path().join("comm")).ok()?;
                    if comm.trim() != "fcitx5" {
                        return None;
                    }
                    let uid = fs::metadata(entry.path()).ok()?.uid();
                    (uid == self_uid).then_some(pid)
                })
                .collect();
            pids.sort_unstable();
            pids.into_iter().next()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn cgroup(&self, pid: u32) -> Option<String> {
        fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
    }

    fn unit_info(&self, unit: &str) -> Option<UnitInfo> {
        let output = std::process::Command::new("systemctl")
            .args([
                "--user",
                "show",
                "-p",
                "Id",
                "-p",
                "MainPID",
                "-p",
                "FragmentPath",
                "-p",
                "DropInPaths",
                "-p",
                "Restart",
                unit,
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let info = parse_unit_show(&String::from_utf8_lossy(&output.stdout));
        (!info.id.is_empty()).then_some(info)
    }

    fn process_env(&self, pid: u32, name: &str) -> Option<String> {
        let bytes = fs::read(format!("/proc/{pid}/environ")).ok()?;
        parse_environ_value(&bytes, name)
    }

    fn process_maps(&self, pid: u32) -> Option<String> {
        fs::read_to_string(format!("/proc/{pid}/maps")).ok()
    }

    fn daemon_reload(&self) -> Result<(), String> {
        let output = std::process::Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output()
            .map_err(|error| format!("cannot run `systemctl --user daemon-reload`: {error}"))?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if stderr.is_empty() {
                format!(
                    "`systemctl --user daemon-reload` exited with {}",
                    output.status
                )
            } else {
                format!("`systemctl --user daemon-reload`: {stderr}")
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Loader environment and drop-in rendering
// ---------------------------------------------------------------------------

/// Split an `FCITX_ADDON_DIRS` value into non-empty entries, preserving order.
pub fn split_addon_dirs(value: &str) -> Vec<String> {
    value
        .split(':')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

/// Derive the fcitx5 system addon library directory from the running process's
/// loaded libraries, falling back to an existing system-looking entry and then
/// [`DEFAULT_SYSTEM_ADDON_DIR`]. The payload dir itself is never mistaken for
/// the system directory.
pub fn derive_system_addon_dir(
    existing: &[String],
    maps: Option<&str>,
    payload_dir: &Path,
) -> PathBuf {
    let payload = payload_dir.to_string_lossy();
    if let Some(maps) = maps {
        for line in maps.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let Some(field) = fields.get(5) else {
                continue;
            };
            let path = field.strip_suffix(" (deleted)").unwrap_or(field);
            if !path.starts_with('/') || path.contains("/warp-scribe/") {
                continue;
            }
            if path.starts_with(&*payload) {
                continue;
            }
            let Some(file_name) = Path::new(path).file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let known_addon_lib = matches!(
                file_name,
                "libdbus.so"
                    | "libimselector.so"
                    | "libkeyboard.so"
                    | "libdbusfrontend.so"
                    | "libwaylandim.so"
                    | "libclassicui.so"
                    | "libkimpanel.so"
                    | "libnotifications.so"
                    | "libquickphrase.so"
                    | "libunicode.so"
            );
            if !known_addon_lib && !path.contains("/fcitx5/") {
                continue;
            }
            let Some(parent) = Path::new(path).parent() else {
                continue;
            };
            if parent.file_name().and_then(|name| name.to_str()) == Some("fcitx5")
                || known_addon_lib
            {
                if parent != payload_dir {
                    return parent.to_path_buf();
                }
            }
        }
    }
    for entry in existing {
        if entry.contains("fcitx5")
            && Path::new(entry) != payload_dir
            && !entry.contains("/warp-scribe/")
        {
            return PathBuf::from(entry);
        }
    }
    PathBuf::from(DEFAULT_SYSTEM_ADDON_DIR)
}

/// Compute the full `FCITX_ADDON_DIRS` value: existing entries preserved in
/// order, then the installed payload dir and the derived system dir added if
/// missing.
pub fn compute_addon_dirs(
    existing: &[String],
    maps: Option<&str>,
    payload_dir: &Path,
) -> (String, PathBuf) {
    let system_dir = derive_system_addon_dir(existing, maps, payload_dir);
    let mut entries: Vec<String> = Vec::new();
    let mut push = |entry: &str| {
        if !entry.is_empty() && !entries.iter().any(|existing| existing == entry) {
            entries.push(entry.to_string());
        }
    };
    for entry in existing {
        push(entry);
    }
    push(&payload_dir.to_string_lossy());
    push(&system_dir.to_string_lossy());
    (entries.join(":"), system_dir)
}

/// Parse the `FCITX_ADDON_DIRS` value out of our drop-in file.
pub fn parse_dropin_addon_dirs(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Environment=") else {
            continue;
        };
        let rest = rest.trim();
        let assignment = if let Some(inner) = rest.strip_prefix('"') {
            inner.split('"').next().unwrap_or(inner)
        } else {
            rest
        };
        if let Some(value) = assignment.strip_prefix("FCITX_ADDON_DIRS=") {
            return Some(value.to_string());
        }
    }
    None
}

/// Render our systemd user drop-in. The marker identifies it as ours for
/// reversal and scanning; `Environment` is quoted only when the value needs it.
pub fn render_dropin(addon_dirs: &str) -> String {
    let assignment = if addon_dirs
        .chars()
        .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\\')
    {
        let escaped = addon_dirs.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"FCITX_ADDON_DIRS={escaped}\"")
    } else {
        format!("FCITX_ADDON_DIRS={addon_dirs}")
    };
    format!(
        "{DROP_IN_MARKER} (addon setup); do not edit by hand.\n[Service]\nEnvironment={assignment}\n"
    )
}

/// True when a drop-in file carries our managed marker.
pub fn is_managed_dropin(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| contents.contains(DROP_IN_MARKER))
}

/// Every managed Warp Scribe drop-in under
/// `$XDG_CONFIG_HOME/systemd/user/*.service.d/`.
pub fn managed_dropins(config_home: &Path) -> Vec<PathBuf> {
    let user_dir = config_home.join("systemd/user");
    let Ok(entries) = fs::read_dir(&user_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("d") {
            continue;
        }
        let candidate = path.join(DROP_IN_FILE_NAME);
        if candidate.is_file() && is_managed_dropin(&candidate) {
            found.push(candidate);
        }
    }
    found.sort();
    found
}

struct LoaderPlan {
    drop_in_path: PathBuf,
    existing_dropin: Option<String>,
    loader_value: String,
    drop_in_contents: String,
}

fn plan_loader(
    paths: &AddonPaths,
    route: &LoaderRoute,
    probe: &dyn SystemProbe,
) -> Option<LoaderPlan> {
    let LoaderRoute::SystemdUser { pid, .. } = route else {
        return None;
    };
    let drop_in_path = route.drop_in_path(paths)?;
    let existing_dropin = fs::read_to_string(&drop_in_path).ok();
    let mut existing: Vec<String> = Vec::new();
    let mut add_entries = |value: &str| {
        for entry in split_addon_dirs(value) {
            if !existing.iter().any(|known| known == &entry) {
                existing.push(entry);
            }
        }
    };
    if let Some(value) = probe.process_env(*pid, "FCITX_ADDON_DIRS") {
        add_entries(&value);
    }
    if let Some(contents) = &existing_dropin
        && let Some(value) = parse_dropin_addon_dirs(contents)
    {
        add_entries(&value);
    }
    let maps = probe.process_maps(*pid);
    let (loader_value, _) = compute_addon_dirs(&existing, maps.as_deref(), &paths.payload_dir);
    let drop_in_contents = render_dropin(&loader_value);
    Some(LoaderPlan {
        drop_in_path,
        existing_dropin,
        loader_value,
        drop_in_contents,
    })
}

fn system_dir_for(probe: &dyn SystemProbe, pid: Option<u32>, payload_dir: &Path) -> PathBuf {
    let Some(pid) = pid else {
        return PathBuf::from(DEFAULT_SYSTEM_ADDON_DIR);
    };
    let existing = probe
        .process_env(pid, "FCITX_ADDON_DIRS")
        .map(|value| split_addon_dirs(&value))
        .unwrap_or_default();
    let maps = probe.process_maps(pid);
    derive_system_addon_dir(&existing, maps.as_deref(), payload_dir)
}

/// The exact fallback steps when no user-owned systemd unit owns fcitx5:
/// the manual environment step and the explicit admin-only install (never
/// executed by the app).
pub fn fallback_steps(paths: &AddonPaths, system_dir: &Path, reason: &str) -> Vec<String> {
    vec![
        format!("Loader route unavailable: {reason}"),
        format!(
            "Manual environment step (if fcitx5 is started outside a systemd user unit): export FCITX_ADDON_DIRS={}:{}",
            paths.payload_dir.display(),
            system_dir.display()
        ),
        format!(
            "Admin fallback (only with explicit approval; the app never writes system dirs): sudo install -m 0644 {} {}",
            paths.installed_library.display(),
            system_dir.join(ADDON_LIBRARY).display()
        ),
        format!(
            "  sudo install -m 0644 {} {}",
            paths.installed_conf.display(),
            Path::new(SYSTEM_ADDON_CONF_DIR).join(ADDON_CONF).display()
        ),
        "Then restart fcitx5 yourself; the app never restarts it.".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// Plans, actions, status and uninstall
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileActionKind {
    Create,
    Update,
    Unchanged,
    Remove,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAction {
    pub path: PathBuf,
    pub action: FileActionKind,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallPlan {
    pub payload: AddonPayload,
    pub paths: AddonPaths,
    pub route: LoaderRoute,
    pub loader_value: Option<String>,
    pub drop_in_path: Option<PathBuf>,
    pub drop_in_contents: Option<String>,
    pub actions: Vec<FileAction>,
    pub fallback: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonStatusReport {
    /// The installed library and addon conf are both present in their
    /// installed locations.
    pub installed: bool,
    pub library_installed: bool,
    pub conf_installed: bool,
    pub payload_conf_installed: bool,
    pub drop_in_installed: bool,
    /// The drop-in exists and its content matches the current desired value.
    pub loader_configured: bool,
    /// The running fcitx5 has our library mapped (or the D-Bus probe reports
    /// it; this field is the read-only process fact).
    pub loaded: bool,
    /// Installed + loader configured + fcitx5 running, but the addon is not
    /// loaded yet: an owner restart of fcitx5 is needed.
    pub restart_needed: bool,
    pub fcitx5_running: bool,
    pub fcitx5_pid: Option<u32>,
    pub unit: Option<String>,
    pub route: LoaderRoute,
    pub drop_in_path: Option<PathBuf>,
    pub loader_value: Option<String>,
    pub payload_dir: PathBuf,
    pub library_path: PathBuf,
    pub addon_conf_path: PathBuf,
    pub notes: Vec<String>,
    /// Exact manual/admin fallback steps; empty when the user-owned route is
    /// available.
    pub manual_steps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallOutcome {
    pub changed: bool,
    pub daemon_reloaded: bool,
    pub daemon_reload_error: Option<String>,
    pub route: LoaderRoute,
    pub loader_value: Option<String>,
    pub drop_in_path: Option<PathBuf>,
    pub actions: Vec<FileAction>,
    pub fallback: Vec<String>,
    pub status: AddonStatusReport,
    pub plan: InstallPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UninstallOutcome {
    pub changed: bool,
    pub daemon_reloaded: bool,
    pub daemon_reload_error: Option<String>,
    pub actions: Vec<FileAction>,
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, AddonInstallError> {
    fs::read(path).map_err(|error| AddonInstallError::Read {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}

fn plan_copy(
    source: &Path,
    destination: &Path,
    description: &str,
) -> Result<FileAction, AddonInstallError> {
    let source_bytes = read_bytes(source)?;
    let action = match fs::read(destination) {
        Ok(existing) if existing == source_bytes => FileActionKind::Unchanged,
        Ok(_) => FileActionKind::Update,
        Err(error) if error.kind() == io::ErrorKind::NotFound => FileActionKind::Create,
        Err(error) => {
            return Err(AddonInstallError::Read {
                path: destination.display().to_string(),
                message: error.to_string(),
            });
        }
    };
    Ok(FileAction {
        path: destination.to_path_buf(),
        action,
        description: description.to_string(),
    })
}

fn plan_write(
    path: &Path,
    contents: &str,
    description: &str,
) -> Result<FileAction, AddonInstallError> {
    let action = match fs::read(path) {
        Ok(existing) if existing == contents.as_bytes() => FileActionKind::Unchanged,
        Ok(_) => FileActionKind::Update,
        Err(error) if error.kind() == io::ErrorKind::NotFound => FileActionKind::Create,
        Err(error) => {
            return Err(AddonInstallError::Read {
                path: path.display().to_string(),
                message: error.to_string(),
            });
        }
    };
    Ok(FileAction {
        path: path.to_path_buf(),
        action,
        description: description.to_string(),
    })
}

fn write_file_if_changed(path: &Path, bytes: &[u8]) -> Result<FileActionKind, AddonInstallError> {
    let action = match fs::read(path) {
        Ok(existing) if existing == bytes => return Ok(FileActionKind::Unchanged),
        Ok(_) => FileActionKind::Update,
        Err(error) if error.kind() == io::ErrorKind::NotFound => FileActionKind::Create,
        Err(error) => {
            return Err(AddonInstallError::Write {
                path: path.display().to_string(),
                message: error.to_string(),
            });
        }
    };
    let write_error = |error: io::Error| AddonInstallError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(write_error)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let temp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temp);
    if let Err(error) = fs::write(&temp, bytes) {
        let _ = fs::remove_file(&temp);
        return Err(write_error(error));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temp, fs::Permissions::from_mode(0o644));
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(write_error(error));
    }
    Ok(action)
}

/// Compute what an install would write without writing anything. `exe_dir`
/// supplies the extracted-release location in tests; production callers pass
/// `None` to use the running executable's directory.
pub fn plan_addon_install(
    env: &Env,
    exe_dir: Option<&Path>,
    probe: &dyn SystemProbe,
) -> Result<InstallPlan, AddonInstallError> {
    let paths = AddonPaths::discover(env)?;
    let payload = locate_payload(env, exe_dir)?;
    let route = discover_route(probe);

    let mut actions = Vec::new();
    actions.push(plan_copy(
        &payload.library,
        &paths.installed_library,
        "install addon library into the user payload directory",
    )?);
    actions.push(plan_copy(
        &payload.conf,
        &paths.installed_conf,
        "install addon conf into the user payload directory",
    )?);
    actions.push(plan_copy(
        &payload.conf,
        &paths.addon_conf,
        "install addon conf into the user fcitx5 addon directory",
    )?);

    let loader = plan_loader(&paths, &route, probe);
    let (loader_value, drop_in_path, drop_in_contents, fallback) = match &loader {
        Some(loader) => {
            let action = plan_write(
                &loader.drop_in_path,
                &loader.drop_in_contents,
                "install the systemd user loader drop-in",
            )?;
            actions.push(action);
            (
                Some(loader.loader_value.clone()),
                Some(loader.drop_in_path.clone()),
                Some(loader.drop_in_contents.clone()),
                Vec::new(),
            )
        }
        None => {
            let reason = route
                .reason()
                .unwrap_or("the systemd user route is unavailable")
                .to_string();
            let pid = probe.fcitx5_pid();
            let system_dir = system_dir_for(probe, pid, &paths.payload_dir);
            let fallback = fallback_steps(&paths, &system_dir, &reason);
            (None, None, None, fallback)
        }
    };

    Ok(InstallPlan {
        payload,
        paths,
        route,
        loader_value,
        drop_in_path,
        drop_in_contents,
        actions,
        fallback,
    })
}

/// Apply without reporting (used by tests that only need status). Kept
/// private; production uses [`install_addon`].
fn apply_plan(
    plan: &InstallPlan,
    probe: &dyn SystemProbe,
) -> Result<InstallOutcome, AddonInstallError> {
    let mut actions = Vec::new();
    let mut changed = false;
    let copies = [
        (
            plan.payload.library.as_path(),
            plan.paths.installed_library.as_path(),
            "install addon library into the user payload directory",
        ),
        (
            plan.payload.conf.as_path(),
            plan.paths.installed_conf.as_path(),
            "install addon conf into the user payload directory",
        ),
        (
            plan.payload.conf.as_path(),
            plan.paths.addon_conf.as_path(),
            "install addon conf into the user fcitx5 addon directory",
        ),
    ];
    for (index, (source, destination, description)) in copies.into_iter().enumerate() {
        let predicted = plan
            .actions
            .get(index)
            .map(|action| action.action)
            .unwrap_or(FileActionKind::Create);
        let actual = if predicted == FileActionKind::Unchanged {
            FileActionKind::Unchanged
        } else {
            let bytes = read_bytes(source)?;
            write_file_if_changed(destination, &bytes)?
        };
        if matches!(actual, FileActionKind::Create | FileActionKind::Update) {
            changed = true;
        }
        actions.push(FileAction {
            path: destination.to_path_buf(),
            action: actual,
            description: description.to_string(),
        });
    }

    let mut daemon_reloaded = false;
    let mut daemon_reload_error = None;
    if let (Some(drop_in_path), Some(contents)) = (&plan.drop_in_path, &plan.drop_in_contents) {
        let predicted = plan
            .actions
            .get(3)
            .map(|action| action.action)
            .unwrap_or(FileActionKind::Create);
        let actual = if predicted == FileActionKind::Unchanged {
            FileActionKind::Unchanged
        } else {
            write_file_if_changed(drop_in_path, contents.as_bytes())?
        };
        if matches!(actual, FileActionKind::Create | FileActionKind::Update) {
            changed = true;
            match probe.daemon_reload() {
                Ok(()) => daemon_reloaded = true,
                Err(error) => daemon_reload_error = Some(error),
            }
        }
        actions.push(FileAction {
            path: drop_in_path.clone(),
            action: actual,
            description: "install the systemd user loader drop-in".to_string(),
        });
    }

    let status = addon_status_inner(&plan.paths, probe);
    Ok(InstallOutcome {
        changed,
        daemon_reloaded,
        daemon_reload_error,
        route: plan.route.clone(),
        loader_value: plan.loader_value.clone(),
        drop_in_path: plan.drop_in_path.clone(),
        actions,
        fallback: plan.fallback.clone(),
        status,
        plan: plan.clone(),
    })
}

/// Install the payload and, when a user-owned systemd route is discovered,
/// the loader drop-in. Idempotent: unchanged files are not rewritten, the
/// second run reports `changed: false`, and `daemon-reload` only runs when the
/// drop-in changed. Never restarts fcitx5 and never writes a system directory.
pub fn install_addon(
    env: &Env,
    exe_dir: Option<&Path>,
    probe: &dyn SystemProbe,
) -> Result<InstallOutcome, AddonInstallError> {
    let plan = plan_addon_install(env, exe_dir, probe)?;
    apply_plan(&plan, probe)
}

/// Read-only status. Never writes files and never calls `daemon-reload`; it
/// reads the installed files, the discovered route, the process environment
/// and `/proc/<pid>/maps` to report installed vs loader configured vs loaded
/// vs restart needed.
pub fn addon_status(
    env: &Env,
    probe: &dyn SystemProbe,
) -> Result<AddonStatusReport, AddonInstallError> {
    let paths = AddonPaths::discover(env)?;
    Ok(addon_status_inner(&paths, probe))
}

fn addon_status_inner(paths: &AddonPaths, probe: &dyn SystemProbe) -> AddonStatusReport {
    let route = discover_route(probe);
    let pid = probe.fcitx5_pid();
    let fcitx5_running = pid.is_some();
    let library_installed = paths.installed_library.is_file();
    let conf_installed = paths.addon_conf.is_file();
    let payload_conf_installed = paths.installed_conf.is_file();
    let installed = library_installed && conf_installed;

    let loader = plan_loader(paths, &route, probe);
    let mut drop_in_path = None;
    let mut drop_in_installed = false;
    let mut loader_configured = false;
    let mut loader_value = None;
    let mut drop_in_stale = false;
    match (&route, &loader) {
        (LoaderRoute::SystemdUser { .. }, Some(loader)) => {
            let existing = loader.existing_dropin.as_deref();
            drop_in_path = Some(loader.drop_in_path.clone());
            drop_in_installed = existing.is_some();
            loader_configured = existing == Some(loader.drop_in_contents.as_str());
            drop_in_stale = existing.is_some() && !loader_configured;
            loader_value = Some(loader.loader_value.clone());
        }
        _ => {
            let scanned = managed_dropins(&paths.config_home);
            if let Some(path) = scanned.first() {
                drop_in_path = Some(path.clone());
                drop_in_installed = true;
                loader_configured = true;
                loader_value = fs::read_to_string(path)
                    .ok()
                    .and_then(|contents| parse_dropin_addon_dirs(&contents));
            }
        }
    }

    let loaded = pid.is_some_and(|pid| {
        probe
            .process_maps(pid)
            .is_some_and(|maps| maps.contains(ADDON_LIBRARY))
    });
    let restart_needed = installed && loader_configured && fcitx5_running && !loaded;

    let mut notes = Vec::new();
    if !installed {
        notes.push(
            "the addon payload is not fully installed; run the addon setup command".to_string(),
        );
    }
    match &route {
        LoaderRoute::Unavailable { reason } => {
            notes.push(format!(
                "the systemd user loader route is unavailable: {reason}"
            ));
        }
        LoaderRoute::SystemdUser { unit, .. } => {
            if !drop_in_installed {
                notes.push(format!(
                    "the loader drop-in for {unit} is not installed; run the addon setup command"
                ));
            } else if drop_in_stale {
                notes.push(
                    "the loader drop-in is out of date; run the addon setup command".to_string(),
                );
            }
        }
    }
    if installed && loader_configured && fcitx5_running && !loaded {
        notes.push("restart fcitx5 to load the addon (the app never restarts it)".to_string());
    }
    if loaded {
        notes.push("the addon is loaded by the running fcitx5".to_string());
    } else if installed && loader_configured && !fcitx5_running {
        notes.push("fcitx5 is not running; start it to load the addon".to_string());
    }

    let manual_steps = match &route {
        LoaderRoute::Unavailable { reason } => {
            let system_dir = system_dir_for(probe, pid, &paths.payload_dir);
            fallback_steps(paths, &system_dir, reason)
        }
        LoaderRoute::SystemdUser { .. } => Vec::new(),
    };

    AddonStatusReport {
        installed,
        library_installed,
        conf_installed,
        payload_conf_installed,
        drop_in_installed,
        loader_configured,
        loaded,
        restart_needed,
        fcitx5_running,
        fcitx5_pid: pid,
        unit: route.unit().map(str::to_string),
        route,
        drop_in_path,
        loader_value,
        payload_dir: paths.payload_dir.clone(),
        library_path: paths.installed_library.clone(),
        addon_conf_path: paths.addon_conf.clone(),
        notes,
        manual_steps,
    }
}

/// Reverse an install: remove only Warp Scribe's owned files and managed
/// drop-ins, leave other files and other drop-ins alone, and run
/// `daemon-reload` only when a drop-in was removed. Never restarts fcitx5 and
/// never touches a system directory or the old `/scribe` addon.
pub fn uninstall_addon(
    env: &Env,
    probe: &dyn SystemProbe,
) -> Result<UninstallOutcome, AddonInstallError> {
    let paths = AddonPaths::discover(env)?;
    let mut actions = Vec::new();
    let mut changed = false;
    let mut removed_drop_in = false;

    let mut drop_ins = managed_dropins(&paths.config_home);
    let route = discover_route(probe);
    if let Some(route_path) = route.drop_in_path(&paths)
        && route_path.is_file()
        && is_managed_dropin(&route_path)
        && !drop_ins.contains(&route_path)
    {
        drop_ins.push(route_path);
    }
    drop_ins.sort();
    drop_ins.dedup();
    let drop_in_dirs: Vec<PathBuf> = drop_ins
        .iter()
        .filter_map(|path| path.parent().map(Path::to_path_buf))
        .collect();

    for path in drop_ins {
        match fs::remove_file(&path) {
            Ok(()) => {
                changed = true;
                removed_drop_in = true;
                actions.push(FileAction {
                    path,
                    action: FileActionKind::Remove,
                    description: "remove the managed systemd user loader drop-in".to_string(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                actions.push(FileAction {
                    path,
                    action: FileActionKind::Missing,
                    description: "remove the managed systemd user loader drop-in".to_string(),
                });
            }
            Err(error) => {
                return Err(AddonInstallError::Write {
                    path: path.display().to_string(),
                    message: error.to_string(),
                });
            }
        }
    }

    let owned = [
        (
            &paths.installed_library,
            "remove the installed addon library",
        ),
        (&paths.installed_conf, "remove the payload addon conf"),
        (&paths.addon_conf, "remove the fcitx5 addon conf"),
    ];
    for (path, description) in owned {
        match fs::remove_file(path) {
            Ok(()) => {
                changed = true;
                actions.push(FileAction {
                    path: path.clone(),
                    action: FileActionKind::Remove,
                    description: description.to_string(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                actions.push(FileAction {
                    path: path.clone(),
                    action: FileActionKind::Missing,
                    description: description.to_string(),
                });
            }
            Err(error) => {
                return Err(AddonInstallError::Write {
                    path: path.display().to_string(),
                    message: error.to_string(),
                });
            }
        }
    }

    // Remove only the directories we may have created, and only when empty.
    let mut maybe_empty = vec![paths.payload_dir.clone(), paths.fcitx_addon_dir.clone()];
    if let Some(parent) = paths.payload_dir.parent() {
        maybe_empty.push(parent.to_path_buf());
    }
    for drop_in_dir in drop_in_dirs {
        maybe_empty.push(drop_in_dir);
    }
    for dir in maybe_empty {
        let _ = fs::remove_dir(&dir);
    }

    let mut daemon_reloaded = false;
    let mut daemon_reload_error = None;
    if removed_drop_in {
        match probe.daemon_reload() {
            Ok(()) => daemon_reloaded = true,
            Err(error) => daemon_reload_error = Some(error),
        }
    }
    Ok(UninstallOutcome {
        changed,
        daemon_reloaded,
        daemon_reload_error,
        actions,
    })
}

// Convenience production entry points using the host probe and the running
// executable's directory for the extracted-release payload candidate.
pub fn plan(env: &Env) -> Result<InstallPlan, AddonInstallError> {
    plan_addon_install(env, None, &HostProbe)
}

pub fn install(env: &Env) -> Result<InstallOutcome, AddonInstallError> {
    install_addon(env, None, &HostProbe)
}

pub fn status(env: &Env) -> Result<AddonStatusReport, AddonInstallError> {
    addon_status(env, &HostProbe)
}

pub fn uninstall(env: &Env) -> Result<UninstallOutcome, AddonInstallError> {
    uninstall_addon(env, &HostProbe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_unit_takes_the_trailing_service_only() {
        assert_eq!(
            parse_cgroup_unit(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/omarchy-fcitx5.service\n"
            )
            .as_deref(),
            Some("omarchy-fcitx5.service")
        );
        assert_eq!(
            parse_cgroup_unit("0::/user.slice/user-1000.slice/session-2.scope"),
            None
        );
        assert_eq!(parse_cgroup_unit(""), None);
    }

    #[test]
    fn environ_parsing_handles_nul_separated_values() {
        let bytes = b"PATH=/bin\0FCITX_ADDON_DIRS=/a:/b\0EMPTY=\0";
        assert_eq!(
            parse_environ_value(bytes, "FCITX_ADDON_DIRS").as_deref(),
            Some("/a:/b")
        );
        assert_eq!(parse_environ_value(bytes, "PATH").as_deref(), Some("/bin"));
        assert_eq!(parse_environ_value(bytes, "MISSING"), None);
        assert_eq!(parse_environ_value(bytes, "EMPTY").as_deref(), Some(""));
    }

    #[test]
    fn unit_show_parsing_reads_all_fields() {
        let info = parse_unit_show(
            "Id=omarchy-fcitx5.service\nMainPID=2008\nFragmentPath=/usr/lib/systemd/user/omarchy-fcitx5.service\nDropInPaths=/a.conf /b.conf\nRestart=always\n",
        );
        assert_eq!(info.id, "omarchy-fcitx5.service");
        assert_eq!(info.main_pid, Some(2008));
        assert_eq!(
            info.fragment_path.as_deref(),
            Some("/usr/lib/systemd/user/omarchy-fcitx5.service")
        );
        assert_eq!(
            info.drop_in_paths,
            vec![PathBuf::from("/a.conf"), PathBuf::from("/b.conf")]
        );
        assert_eq!(info.restart.as_deref(), Some("always"));

        let empty = parse_unit_show("Id=x.service\nMainPID=0\nDropInPaths=\n");
        assert_eq!(empty.main_pid, Some(0));
        assert!(empty.drop_in_paths.is_empty());
        assert_eq!(empty.fragment_path, None);
    }

    #[test]
    fn dropin_content_round_trips_and_quotes_when_needed() {
        let content = render_dropin("/home/u/.local/share/warp-scribe/fcitx5:/usr/lib/fcitx5");
        assert!(content.contains(DROP_IN_MARKER));
        assert!(content.contains(
            "Environment=FCITX_ADDON_DIRS=/home/u/.local/share/warp-scribe/fcitx5:/usr/lib/fcitx5"
        ));
        assert_eq!(
            parse_dropin_addon_dirs(&content).as_deref(),
            Some("/home/u/.local/share/warp-scribe/fcitx5:/usr/lib/fcitx5")
        );
        let quoted = render_dropin("/tmp/a b:/usr/lib/fcitx5");
        assert!(quoted.contains("Environment=\"FCITX_ADDON_DIRS=/tmp/a b:/usr/lib/fcitx5\""));
        assert_eq!(
            parse_dropin_addon_dirs(&quoted).as_deref(),
            Some("/tmp/a b:/usr/lib/fcitx5")
        );
    }

    #[test]
    fn system_dir_is_derived_and_payload_is_not_mistaken_for_system() {
        let payload = Path::new("/home/u/.local/share/warp-scribe/fcitx5");
        let maps = "/7f00 r-xp 0000 08:01 1 /home/u/.local/share/warp-scribe/fcitx5/libwarp_scribe_commit.so\n7f01 r-xp 0000 08:01 2 /opt/fcitx5/lib/libdbus.so (deleted)\n";
        let (value, system) = compute_addon_dirs(&[], Some(maps), payload);
        assert_eq!(system, PathBuf::from("/opt/fcitx5/lib"));
        assert_eq!(
            value,
            "/home/u/.local/share/warp-scribe/fcitx5:/opt/fcitx5/lib"
        );
        assert!(!value.contains("/usr/lib/fcitx5"));
    }

    #[test]
    fn existing_entries_are_preserved_and_default_is_kept() {
        let payload = Path::new("/home/u/.local/share/warp-scribe/fcitx5");
        let (value, system) = compute_addon_dirs(&["/custom/addons".to_string()], None, payload);
        assert_eq!(system, PathBuf::from("/usr/lib/fcitx5"));
        assert_eq!(
            value,
            "/custom/addons:/home/u/.local/share/warp-scribe/fcitx5:/usr/lib/fcitx5"
        );
        let (value, _) = compute_addon_dirs(
            &[
                "/usr/lib/fcitx5".to_string(),
                "/custom".to_string(),
                "/usr/lib/fcitx5".to_string(),
            ],
            None,
            payload,
        );
        assert_eq!(
            value,
            "/usr/lib/fcitx5:/custom:/home/u/.local/share/warp-scribe/fcitx5"
        );
    }
}
