//! The small app-side seam for the T30–T32 panels: key verification,
//! diagnostics, addon setup and the installed console-client path.
//!
//! Everything here is called off the GPUI foreground thread: the panels spawn
//! each request on the background executor and poll the result on a timer.
//! Production wires [`ProductionServices`] in `main`; headless probes inject a
//! fake implementation through `Host::set_panel_services` so no test touches
//! the live API, D-Bus/fcitx5, the owner's key or the desktop.
//!
//! The key value itself never crosses this seam in a report: verification
//! takes an optional candidate borrowed for the handshake and returns only the
//! core's [`KeyCheck`] sentence (scrubbed of the key by the core).

use std::path::{Path, PathBuf};

use warp_scribe_core::addon_install::{
    self, AddonInstallError, AddonStatusReport, InstallOutcome, LoaderRoute,
};
use warp_scribe_core::doctor::{self, Check, Options, Report};
use warp_scribe_core::key;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::provider::{self, KeyCheck};
use warp_scribe_core::snippet;

/// A plain view of the read-only addon status, safe to keep in app state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonStatusView {
    pub installed: bool,
    pub library_installed: bool,
    pub conf_installed: bool,
    pub loader_configured: bool,
    pub loaded: bool,
    /// Installed, loader configured and fcitx5 running, but the addon is not
    /// loaded yet: the owner needs to restart fcitx5 themselves.
    pub restart_needed: bool,
    pub fcitx5_running: bool,
    pub fcitx5_pid: Option<u32>,
    pub unit: Option<String>,
    pub route: String,
    pub drop_in_path: Option<PathBuf>,
    pub payload_dir: PathBuf,
    pub library_path: PathBuf,
    pub addon_conf_path: PathBuf,
    pub notes: Vec<String>,
    /// Exact manual/admin fallback steps; empty when the user-owned route is
    /// available.
    pub manual_steps: Vec<String>,
}

impl AddonStatusView {
    pub fn from_report(report: &AddonStatusReport) -> Self {
        let route = match &report.route {
            LoaderRoute::SystemdUser { unit, .. } => format!("systemd user unit {unit}"),
            LoaderRoute::Unavailable { reason } => format!("unavailable: {reason}"),
        };
        Self {
            installed: report.installed,
            library_installed: report.library_installed,
            conf_installed: report.conf_installed,
            loader_configured: report.loader_configured,
            loaded: report.loaded,
            restart_needed: report.restart_needed,
            fcitx5_running: report.fcitx5_running,
            fcitx5_pid: report.fcitx5_pid,
            unit: report.unit.clone(),
            route,
            drop_in_path: report.drop_in_path.clone(),
            payload_dir: report.payload_dir.clone(),
            library_path: report.library_path.clone(),
            addon_conf_path: report.addon_conf_path.clone(),
            notes: report.notes.clone(),
            manual_steps: report.manual_steps.clone(),
        }
    }

    /// A one-line summary for onboarding/readiness.
    pub fn summary_line(&self) -> String {
        if self.loaded {
            "Addon loaded in the running fcitx5.".to_string()
        } else if self.restart_needed {
            "Addon installed. Restart fcitx5 yourself to load it; Warp Scribe never restarts it."
                .to_string()
        } else if self.installed {
            "Addon installed, but it is not loaded in the running fcitx5.".to_string()
        } else {
            "Addon is not installed yet.".to_string()
        }
    }
}

/// What one install attempt changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonInstallView {
    pub changed: bool,
    pub daemon_reloaded: bool,
    pub daemon_reload_error: Option<String>,
    pub fallback: Vec<String>,
    pub status: AddonStatusView,
}

impl AddonInstallView {
    pub fn from_outcome(outcome: &InstallOutcome) -> Self {
        Self {
            changed: outcome.changed,
            daemon_reloaded: outcome.daemon_reloaded,
            daemon_reload_error: outcome.daemon_reload_error.clone(),
            fallback: outcome.fallback.clone(),
            status: AddonStatusView::from_report(&outcome.status),
        }
    }
}

/// The panel operations the UI needs. Implementations must be safe to call
/// from a background thread and must never log or return the API key value.
pub trait PanelServices: Send + Sync + 'static {
    /// Verify `candidate` in memory, or the current env/key-file key when
    /// `None`, using the free realtime handshake (no audio upload).
    fn verify_key(&self, paths: &Paths, env: &Env, candidate: Option<&str>) -> KeyCheck;

    /// Offline doctor checks; read-only and never auto-launches the app.
    fn doctor(&self, env: &Env) -> Report;

    /// Read-only addon status.
    fn addon_status(&self, env: &Env) -> Result<AddonStatusView, String>;

    /// Install the addon payload and user drop-in. Never restarts fcitx5.
    fn addon_install(&self, env: &Env) -> Result<AddonInstallView, String>;

    /// The installed console-client path the generated Hyprland snippet calls.
    fn cli_path(&self, executable: &Path) -> PathBuf {
        default_cli_path(executable)
    }
}

/// The production implementation over `warp-scribe-core`.
pub struct ProductionServices;

impl PanelServices for ProductionServices {
    fn verify_key(&self, paths: &Paths, env: &Env, candidate: Option<&str>) -> KeyCheck {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => {
                let provider = provider::provider();
                runtime.block_on(doctor::verify_key_candidate(
                    paths, env, candidate, &provider,
                ))
            }
            Err(error) => KeyCheck::Refused {
                reason: format!("cannot start the key-verification runtime: {error}"),
            },
        }
    }

    fn doctor(&self, env: &Env) -> Report {
        doctor::run(env, &Options::default())
    }

    fn addon_status(&self, env: &Env) -> Result<AddonStatusView, String> {
        addon_install::status(env)
            .map(|report| AddonStatusView::from_report(&report))
            .map_err(|error| error.to_string())
    }

    fn addon_install(&self, env: &Env) -> Result<AddonInstallView, String> {
        addon_install::install(env)
            .map(|outcome| AddonInstallView::from_outcome(&outcome))
            .map_err(|error| error.to_string())
    }
}

/// The headless-probe default: no network, no D-Bus, no system commands.
/// Production replaces it with [`ProductionServices`] before `Host::start`.
#[derive(Default)]
pub struct NoopServices;

impl PanelServices for NoopServices {
    fn verify_key(&self, _paths: &Paths, _env: &Env, _candidate: Option<&str>) -> KeyCheck {
        KeyCheck::Refused {
            reason: "key verification is not configured in this host".to_string(),
        }
    }

    fn doctor(&self, _env: &Env) -> Report {
        Report::new(vec![Check::fail(
            "runtime",
            "diagnostics are not configured in this host",
            "start the app with its production panel services",
        )])
    }

    fn addon_status(&self, _env: &Env) -> Result<AddonStatusView, String> {
        Err("addon status is not configured in this host".to_string())
    }

    fn addon_install(&self, _env: &Env) -> Result<AddonInstallView, String> {
        Err(addon_install_error_sentence(
            &AddonInstallError::MissingPayload(
                "addon setup is not configured in this host".to_string(),
            ),
        ))
    }
}

pub fn addon_install_error_sentence(error: &AddonInstallError) -> String {
    error.to_string()
}

/// The console-client sibling of the running GUI binary. Mirrors the core
/// snippet module's rule (`warp-scribe` -> `warp-scribe-cli`), with the
/// installed `~/.local/bin` fallback when the running executable is not the
/// GUI's name (for example `cargo test`).
pub fn default_cli_path(executable: &Path) -> PathBuf {
    if let Some(name) = executable.file_name()
        && (name == "warp-scribe" || name == "warp-scribe.exe")
    {
        return executable.with_file_name(if name == "warp-scribe.exe" {
            "warp-scribe-cli.exe"
        } else {
            "warp-scribe-cli"
        });
    }
    snippet::installed_cli_path()
}

/// The result of one key verification job, off the UI thread. `store_error`
/// is separate from verification so a verification success followed by a
/// write failure is reported honestly and never pretends the key was saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyJobOutcome {
    Verified {
        model: String,
        stored: bool,
        store_error: Option<String>,
        key_present: bool,
        source_line: Option<String>,
        warnings: Vec<String>,
    },
    Refused(String),
}

/// Verify a candidate (optionally storing it only after a valid handshake) or
/// the current key. The key value is borrowed in memory only; it is never
/// included in the outcome, a log or an error.
pub fn run_key_job(
    services: &dyn PanelServices,
    paths: &Paths,
    env: &Env,
    candidate: Option<String>,
    save: bool,
) -> KeyJobOutcome {
    let check = services.verify_key(paths, env, candidate.as_deref());
    match check {
        KeyCheck::Valid { model } => {
            let mut stored = false;
            let mut store_error = None;
            if save && let Some(value) = candidate.as_deref() {
                match key::store(paths, value) {
                    Ok(()) => stored = true,
                    Err(error) => store_error = Some(error.to_string()),
                }
            }
            let loaded = key::load(paths, env);
            KeyJobOutcome::Verified {
                model,
                stored,
                store_error,
                key_present: loaded.present(),
                source_line: loaded.source_line(),
                warnings: loaded.warnings,
            }
        }
        KeyCheck::Refused { reason } => KeyJobOutcome::Refused(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_path_is_the_sibling_of_the_gui_binary() {
        assert_eq!(
            default_cli_path(Path::new("/opt/warp-scribe/bin/warp-scribe")),
            PathBuf::from("/opt/warp-scribe/bin/warp-scribe-cli")
        );
        assert_eq!(
            default_cli_path(Path::new("C:/warp-scribe.exe")),
            PathBuf::from("C:/warp-scribe-cli.exe")
        );
    }
}
