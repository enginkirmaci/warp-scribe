//! The small app-side seam for the T30–T32 panels: key verification,
//! diagnostics, addon setup, platform readiness and the installed
//! console-client path.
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

#[cfg(not(windows))]
use warp_scribe_core::addon_install;
use warp_scribe_core::addon_install::{
    AddonInstallError, AddonStatusReport, InstallOutcome, LoaderRoute,
};
use warp_scribe_core::doctor::{self, Check, Options, Report};
use warp_scribe_core::key;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::provider::{self, KeyCheck};
use warp_scribe_core::snippet;
use warp_scribe_core::whisper::{self, ModelState, WhisperModel};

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

/// Best-effort platform readiness for the Windows setup page.
///
/// `ready` covers the native input and capture backends, not the presence of a
/// physical microphone. Missing capture hardware is guidance in `summary` and
/// `notes`; it never blocks finishing first-run setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformReadinessView {
    pub ready: bool,
    pub summary: String,
    pub notes: Vec<String>,
}

impl PlatformReadinessView {
    pub fn ready(summary: impl Into<String>) -> Self {
        Self {
            ready: true,
            summary: summary.into(),
            notes: Vec::new(),
        }
    }

    pub fn not_ready(summary: impl Into<String>) -> Self {
        Self {
            ready: false,
            summary: summary.into(),
            notes: Vec::new(),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

impl Default for PlatformReadinessView {
    fn default() -> Self {
        Self::ready("Platform readiness was not checked by this host.")
    }
}

/// A plain view of the selected local Whisper model state for the settings and
/// onboarding cards. `Downloading` is derived from the private `.part` file
/// while an explicit download runs, so a UI can poll progress cheaply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelStatusView {
    Missing,
    Downloading { downloaded: u64, total: u64 },
    Ready { path: PathBuf, size: u64 },
    Invalid { reason: String },
}

impl ModelStatusView {
    pub fn from_state(state: ModelState) -> Self {
        match state {
            ModelState::Missing => Self::Missing,
            ModelState::Downloading { downloaded, total } => {
                Self::Downloading { downloaded, total }
            }
            ModelState::Ready { path, size } => Self::Ready { path, size },
            ModelState::Invalid { reason, .. } => Self::Invalid { reason },
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Percent complete while a download is running (0-100), rounded to the
    /// nearest whole percent so the pinned odd byte total shows 50% at half.
    pub fn progress_percent(&self) -> Option<u8> {
        match self {
            Self::Downloading { downloaded, total } if *total > 0 => {
                let downloaded = u128::from((*downloaded).min(*total));
                let total = u128::from(*total);
                Some(((downloaded * 100 + total / 2) / total).min(100) as u8)
            }
            _ => None,
        }
    }

    /// One safe sentence for the card.
    pub fn summary_line(&self) -> String {
        self.summary_line_for(WhisperModel::MediumQ8_0)
    }

    /// One safe sentence for the card naming the selected model.
    pub fn summary_line_for(&self, model: WhisperModel) -> String {
        let name = model.display_name();
        match self {
            Self::Missing => format!("{name} model not downloaded yet."),
            Self::Downloading { downloaded, total } => format!(
                "Downloading {name} model: {}% ({} of {} MB).",
                self.progress_percent().unwrap_or(0),
                downloaded / 1_000_000,
                total / 1_000_000
            ),
            Self::Ready { size, .. } => {
                format!("{name} model ready ({} MB, verified).", size / 1_000_000)
            }
            Self::Invalid { reason } => {
                format!("{name} model is not usable ({reason}); download it again.")
            }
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

    /// Read the default local Whisper model status. May hash the model file
    /// once per process (cached), so callers run it off the foreground thread.
    fn model_status(&self, _env: &Env) -> ModelStatusView {
        ModelStatusView::Missing
    }

    /// Read the selected local Whisper model status. Implementations that know
    /// only one model fall back to [`Self::model_status`].
    fn model_status_for(&self, env: &Env, _model: WhisperModel) -> ModelStatusView {
        self.model_status(env)
    }

    /// Explicitly download and verify the default pinned local model.
    /// Blocking; the UI runs it on the background executor and polls
    /// `model_status` for `.part` progress. Never called automatically.
    fn download_model(&self, _env: &Env) -> Result<ModelStatusView, String> {
        Err("model download is not configured in this host".to_string())
    }

    /// Explicitly download and verify the selected pinned local model.
    fn download_model_for(
        &self,
        env: &Env,
        _model: WhisperModel,
    ) -> Result<ModelStatusView, String> {
        self.download_model(env)
    }

    /// Best-effort readiness of the native input/capture platform.
    ///
    /// The default is deliberately hardware-free so headless fakes and custom
    /// hosts do not need a microphone: it reports ready with an honest "not
    /// checked" sentence. `ProductionServices` overrides it on Windows with
    /// compiled native support plus the read-only capture endpoint probe;
    /// absent hardware stays guidance and does not clear `ready`.
    fn platform_readiness(&self, _env: &Env) -> PlatformReadinessView {
        PlatformReadinessView::default()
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

    #[cfg(not(windows))]
    fn doctor(&self, env: &Env) -> Report {
        doctor::run(env, &Options::default())
    }

    #[cfg(windows)]
    fn doctor(&self, env: &Env) -> Report {
        let mut report = doctor::run(env, &Options::default());
        // The shared doctor keeps its stable Linux check ids. Drop any that
        // still reach the UI while the Windows diagnostic checks are being
        // ported, so Settings never presents Linux-only remediation on Windows.
        report
            .checks
            .retain(|check| !is_linux_only_doctor_check(check.id));
        report
    }

    #[cfg(not(windows))]
    fn addon_status(&self, env: &Env) -> Result<AddonStatusView, String> {
        addon_install::status(env)
            .map(|report| AddonStatusView::from_report(&report))
            .map_err(|error| error.to_string())
    }

    #[cfg(windows)]
    fn addon_status(&self, _env: &Env) -> Result<AddonStatusView, String> {
        Err("The fcitx5 addon is not applicable on Windows; Warp Scribe uses native Windows input instead.".to_string())
    }

    #[cfg(not(windows))]
    fn addon_install(&self, env: &Env) -> Result<AddonInstallView, String> {
        addon_install::install(env)
            .map(|outcome| AddonInstallView::from_outcome(&outcome))
            .map_err(|error| error.to_string())
    }

    #[cfg(windows)]
    fn addon_install(&self, _env: &Env) -> Result<AddonInstallView, String> {
        Err("The fcitx5 addon is not applicable on Windows and cannot be installed; Warp Scribe uses native Windows input instead.".to_string())
    }

    fn model_status(&self, env: &Env) -> ModelStatusView {
        self.model_status_for(env, WhisperModel::MediumQ8_0)
    }

    fn model_status_for(&self, env: &Env, model: WhisperModel) -> ModelStatusView {
        match Paths::discover(env) {
            Ok(paths) => {
                ModelStatusView::from_state(whisper::model_state_for(&paths.models_dir, model))
            }
            Err(error) => ModelStatusView::Invalid {
                reason: error.to_string(),
            },
        }
    }

    fn download_model(&self, env: &Env) -> Result<ModelStatusView, String> {
        self.download_model_for(env, WhisperModel::MediumQ8_0)
    }

    fn download_model_for(
        &self,
        env: &Env,
        model: WhisperModel,
    ) -> Result<ModelStatusView, String> {
        let paths = Paths::discover(env).map_err(|error| error.to_string())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("cannot start the download runtime: {error}"))?;
        runtime
            .block_on(whisper::download_model(
                &paths.models_dir,
                &whisper::pinned_model_for(model),
            ))
            .map_err(|error| error.to_string())?;
        Ok(self.model_status_for(env, model))
    }

    #[cfg(windows)]
    fn platform_readiness(&self, _env: &Env) -> PlatformReadinessView {
        windows_platform_readiness(warp_scribe_core::audio_windows::capture_readiness())
    }
}

#[cfg(windows)]
fn is_linux_only_doctor_check(id: &str) -> bool {
    matches!(
        id,
        "bin_pw_record"
            | "bin_pw_play"
            | "bin_wl_copy"
            | "bin_wl_paste"
            | "keybinding"
            | "wayland_protocols"
            | "fcitx5_service"
            | "addon_loader"
            | "addon_loaded"
            | "addon_probe"
    )
}

/// Map the read-only WASAPI endpoint probe into user-facing Windows readiness.
/// Native input/capture support is compiled in, so every variant is `ready`;
/// no default endpoint or an enumeration failure is guidance only.
#[cfg(windows)]
fn windows_platform_readiness(
    capture: warp_scribe_core::audio_windows::CaptureReadiness,
) -> PlatformReadinessView {
    use warp_scribe_core::audio_windows::CaptureReadiness;

    match capture {
        CaptureReadiness::Ready => PlatformReadinessView::ready(
            "Native Windows input and capture support is ready. Windows reports a default capture input.",
        )
        .with_note(
            "This is a read-only endpoint check: it did not record or test sound. A reported input does not prove the microphone is unmuted, allowed by Windows privacy settings, or producing speech.",
        ),
        CaptureReadiness::NoDevice => PlatformReadinessView::ready(
            "Native Windows input and capture support is ready. Windows reports no active default microphone input.",
        )
        .with_note(
            "This read-only check did not record or test sound. You can finish setup without a microphone. Connect or enable one and choose it as the input device in Windows Sound settings before dictating.",
        ),
        CaptureReadiness::Unavailable => PlatformReadinessView::ready(
            "Native Windows input and capture support is ready. The read-only microphone check could not query Windows audio devices.",
        )
        .with_note(
            "This read-only check did not record or test sound. You can finish setup now. Retry this check, and check Windows Sound settings if dictation hears nothing.",
        ),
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

    #[cfg(windows)]
    #[test]
    fn windows_readiness_guides_capture_without_blocking_finish() {
        use warp_scribe_core::audio_windows::CaptureReadiness;

        for capture in [
            CaptureReadiness::Ready,
            CaptureReadiness::NoDevice,
            CaptureReadiness::Unavailable,
        ] {
            let view = windows_platform_readiness(capture);
            assert!(view.ready, "native platform support is ready: {capture:?}");
            assert!(!view.summary.is_empty());
            assert!(!view.notes.is_empty());
            let copy = format!("{} {}", view.summary, view.notes.join(" ")).to_ascii_lowercase();
            for linux_only in [
                "fcitx", "hyprland", "wayland", "systemd", "d-bus", "dbus", "addon", "mpris",
                "pw-", "wl-",
            ] {
                assert!(
                    !copy.contains(linux_only),
                    "readiness copy mentions {linux_only}: {copy}"
                );
            }
            for phrase in ["read-only", "did not record", "windows"] {
                assert!(copy.contains(phrase), "missing {phrase}: {copy}");
            }
        }

        let ready = windows_platform_readiness(CaptureReadiness::Ready);
        assert!(ready.summary.contains("reports a default capture input"));
        let none = windows_platform_readiness(CaptureReadiness::NoDevice);
        assert!(
            none.summary
                .contains("reports no active default microphone input")
        );
        assert!(
            none.notes
                .join(" ")
                .contains("finish setup without a microphone")
        );
        let unavailable = windows_platform_readiness(CaptureReadiness::Unavailable);
        assert!(
            unavailable
                .summary
                .contains("could not query Windows audio devices")
        );
        assert!(unavailable.notes.join(" ").contains("Retry this check"));
    }

    #[cfg(windows)]
    #[test]
    fn headless_default_readiness_is_ready_and_says_it_was_not_checked() {
        let view = NoopServices.platform_readiness(&Env::default());
        assert!(view.ready);
        assert!(view.summary.contains("not checked by this host"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_production_addon_surfaces_are_not_applicable() {
        let services = ProductionServices;
        let env = Env::default();
        let status = services
            .addon_status(&env)
            .expect_err("Windows has no fcitx5 addon status");
        assert!(status.contains("not applicable on Windows"));
        assert!(status.contains("native Windows input"));
        let install = services
            .addon_install(&env)
            .expect_err("Windows never installs the fcitx5 addon");
        assert!(install.contains("not applicable on Windows"));
        assert!(install.contains("cannot be installed"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_doctor_filter_drops_only_known_linux_only_check_ids() {
        for id in [
            "bin_pw_record",
            "bin_pw_play",
            "bin_wl_copy",
            "bin_wl_paste",
            "keybinding",
            "wayland_protocols",
            "fcitx5_service",
            "addon_loader",
            "addon_loaded",
            "addon_probe",
        ] {
            assert!(is_linux_only_doctor_check(id), "{id}");
        }
        for id in [
            "paths",
            "config",
            "key_present",
            "key_permissions",
            "inject_fallback",
            "autostart",
            "recovery",
        ] {
            assert!(!is_linux_only_doctor_check(id), "{id}");
        }
    }
}
