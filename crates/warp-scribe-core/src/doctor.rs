//! Read-only diagnostics and API-key verification (T29).
//!
//! `doctor [--json] [--online]` explains why dictation is not working without
//! editing files, changing services, starting the app or touching the
//! microphone. Every check has a stable id, a level (`ok`, `warn`, `fail`), a
//! one-line message and a non-empty hint. Any `fail` makes the command exit 1;
//! warnings never change the exit status.
//!
//! `--online` and `verify-key` use the provider's realtime handshake through
//! [`TranscriptionProvider::verify_key`] (or [`verify_key_candidate`] for a
//! candidate key): no audio is uploaded and the key value is never printed,
//! even if a server echoes it back. The report is scrubbed against the
//! loaded key before it is returned.
//!
//! The production entry points are [`run`] and [`run_verify_key`]. Tests and
//! other callers that need fakes use [`check_with`], [`verify_key_with`] and
//! [`verify_key_candidate`], which take the provider, probe, addon client and
//! Wayland capability explicitly. The UI hook is T30; this module has no GPUI
//! dependency.

use std::fs;
#[cfg(not(windows))]
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use thiserror::Error;

use crate::addon_install::{self, SystemProbe};
#[cfg(not(windows))]
use crate::addon_install::{AddonStatusReport, LoaderRoute};
use crate::autostart;
use crate::door::{DoorClient, DoorError};
use crate::fcitx::{AddonClient, AddonError, ZbusAddonClient};
use crate::key::{self, ApiKey, KeySource, LoadedKey};
use crate::media::{TICKET_VERSION, Ticket as MediaTicket};
use crate::paths::{Env, Paths};
use crate::provider::{self, KeyCheck, LiveOptions, ProviderError, TranscriptionProvider};
use crate::recovery;
#[cfg(not(windows))]
use crate::settings::InjectMode;
use crate::settings::{Engine, Settings};
#[cfg(not(windows))]
use crate::snippet;

/// The `warp-scribe-cli doctor` command line, for the CLI to print.
pub const USAGE: &str = "\
Usage: warp-scribe-cli doctor [--json] [--online]

Explain why dictation is not working. Read-only: no file is edited and no
service is changed.

  --json     print the checks as a pretty JSON array
  --online   verify the API key with a realtime handshake (uses the network;
             no audio is uploaded)";

/// The `warp-scribe-cli verify-key` command line.
pub const VERIFY_KEY_USAGE: &str = "\
Usage: warp-scribe-cli verify-key

Verify the current stored/environment API key with a realtime handshake (no
audio is uploaded). Prints `valid` or the reason and exits 0 only when valid.";

/// Stable check ids. The CLI contract, the UI and tests use these names.
pub mod ids {
    pub const PATHS: &str = "paths";
    pub const RUNTIME: &str = "runtime";
    pub const CONFIG: &str = "config";
    pub const LANGUAGE: &str = "language";
    pub const KEY_PRESENT: &str = "key_present";
    pub const KEY_PERMISSIONS: &str = "key_permissions";
    pub const KEY_ONLINE: &str = "key_online";
    pub const BIN_PW_RECORD: &str = "bin_pw_record";
    pub const BIN_PW_PLAY: &str = "bin_pw_play";
    pub const BIN_WL_COPY: &str = "bin_wl_copy";
    pub const BIN_WL_PASTE: &str = "bin_wl_paste";
    pub const KEYBINDING: &str = "keybinding";
    pub const WAYLAND_PROTOCOLS: &str = "wayland_protocols";
    pub const FCITX5_SERVICE: &str = "fcitx5_service";
    pub const ADDON_LOADER: &str = "addon_loader";
    pub const ADDON_LOADED: &str = "addon_loaded";
    pub const ADDON_PROBE: &str = "addon_probe";
    pub const INJECT_FALLBACK: &str = "inject_fallback";
    pub const APP: &str = "app";
    pub const AUTOSTART: &str = "autostart";
    pub const MEDIA_TICKET: &str = "media_ticket";
    pub const RECOVERY: &str = "recovery";
    pub const SPOOL: &str = "spool";
    pub const HISTORY: &str = "history";
    /// Local Whisper Medium model file state for `engine = whisper`.
    pub const LOCAL_MODEL: &str = "local_model";
    /// Local Whisper engine CPU/thread readiness for `engine = whisper`.
    pub const LOCAL_RUNTIME: &str = "local_runtime";
    /// Windows: native WASAPI capture availability/privacy note.
    pub const WASAPI_CAPTURE: &str = "wasapi_capture";
    /// Windows: foreground input hook and non-injectable target safety note.
    pub const FOREGROUND_INPUT: &str = "foreground_input";
    /// Windows: explicit statement that no old-app data is imported or read.
    pub const NO_OLD_APP_IMPORT: &str = "no_old_app_import";
}

/// Above this the spool earns a warning: takes are kept until the user acts.
pub const SPOOL_WARN_BYTES: u64 = 50 * 1024 * 1024;

const ADDON_PROBE_TIMEOUT: Duration = Duration::from_millis(800);
const MAX_DETAIL: usize = 220;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    pub const fn is_fail(self) -> bool {
        matches!(self, Self::Fail)
    }
}

impl std::fmt::Display for Level {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One diagnosis line. `hint` is always non-empty, even for `ok`; the human
/// renderer prints hints only for warnings and failures so the list stays
/// readable, while `--json` always carries every hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub level: Level,
    pub message: String,
    pub hint: String,
}

impl Check {
    pub fn new(
        id: &'static str,
        level: Level,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            id,
            level,
            message: message.into(),
            hint: hint.into(),
        }
    }

    pub fn ok(id: &'static str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::new(id, Level::Ok, message, hint)
    }

    pub fn warn(id: &'static str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::new(id, Level::Warn, message, hint)
    }

    pub fn fail(id: &'static str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::new(id, Level::Fail, message, hint)
    }

    pub fn is_fail(&self) -> bool {
        self.level.is_fail()
    }
}

/// The diagnosis. Any failed check makes `doctor` exit 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn new(checks: Vec<Check>) -> Self {
        Self { checks }
    }

    pub fn get(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|check| check.id == id)
    }

    pub fn failed(&self) -> bool {
        self.checks.iter().any(Check::is_fail)
    }

    /// 0 when every check is `ok` or `warn`, 1 when any hard check failed.
    pub fn exit_code(&self) -> u8 {
        u8::from(self.failed())
    }

    /// `(ok, warn, fail)`.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut ok = 0;
        let mut warn = 0;
        let mut fail = 0;
        for check in &self.checks {
            match check.level {
                Level::Ok => ok += 1,
                Level::Warn => warn += 1,
                Level::Fail => fail += 1,
            }
        }
        (ok, warn, fail)
    }

    /// The JSON contract: a pretty array of `{id, level, message, hint}`.
    /// Ends with a newline for direct printing.
    pub fn to_json(&self) -> String {
        let mut output =
            serde_json::to_string_pretty(&self.checks).unwrap_or_else(|_| "[]".to_string());
        output.push('\n');
        output
    }

    /// JSON when asked, otherwise one line per check plus hints for problems.
    pub fn render(&self, json: bool) -> String {
        if json {
            return self.to_json();
        }
        let (ok, warn, fail) = self.counts();
        let mut lines = vec![format!(
            "warp-scribe doctor: {fail} failure(s), {warn} warning(s), {ok} ok"
        )];
        for check in &self.checks {
            lines.push(format!(
                "{:<4}  {}: {}",
                check.level.as_str(),
                check.id,
                check.message
            ));
            if check.level != Level::Ok {
                lines.push(format!("      hint: {}", check.hint));
            }
        }
        let mut output = lines.join("\n");
        output.push('\n');
        output
    }

    /// Never let an API key reach a message or hint, even if a server echoes
    /// it back. Also used for candidate-key verification reasons.
    fn redact(&mut self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        for check in &mut self.checks {
            check.message = redact_secret(&check.message, secret);
            check.hint = redact_secret(&check.hint, secret);
        }
    }
}

/// `warp-scribe-cli doctor` options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub json: bool,
    pub online: bool,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UsageError {
    #[error("unexpected argument `{0}`")]
    Unexpected(String),
}

/// Parse `doctor` arguments. `--help` is handled by the CLI, which prints
/// [`USAGE`].
pub fn parse_args(args: &[String]) -> Result<Options, UsageError> {
    let mut options = Options::default();
    for arg in args {
        match arg.as_str() {
            "--json" => options.json = true,
            "--online" => options.online = true,
            other => return Err(UsageError::Unexpected(other.to_string())),
        }
    }
    Ok(options)
}

/// What the app-door check found without starting anything. Tests inject it
/// through [`DoctorDeps`]; production probes the running app's door read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppStatus {
    Running { phase: String, model: String },
    NotRunning,
    Error(String),
}

/// What the read-only Wayland protocol probe found. `None` in [`DoctorDeps`]
/// means "discover from the environment"; tests set an explicit value so they
/// never touch the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaylandStatus {
    Available { missing: Vec<&'static str> },
    Unavailable(String),
}

/// The addon D-Bus client, or the connect failure that prevented probing.
pub enum AddonProbe<'a> {
    Client(&'a dyn AddonClient),
    Unavailable(AddonError),
}

/// Explicit dependencies for [`check_with`]. Production builds these in
/// [`check`]; tests pass fakes so no live fcitx5/D-Bus/compositor/API is
/// touched.
pub struct DoctorDeps<'a> {
    pub system: &'a dyn SystemProbe,
    pub addon: AddonProbe<'a>,
    pub provider: &'a dyn TranscriptionProvider,
    /// `None` discovers from the environment (production).
    pub wayland: Option<WaylandStatus>,
    /// `None` probes the running app's door read-only (production).
    pub app: Option<AppStatus>,
}

/// Run the checks on a current-thread runtime. This is what the CLI calls.
pub fn run(env: &Env, options: &Options) -> Report {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(check(env, options)),
        Err(error) => Report::new(vec![Check::fail(
            ids::RUNTIME,
            format!("cannot start the async runtime: {error}"),
            "this is a Warp Scribe bug; report it with the output of `warp-scribe-cli --version`",
        )]),
    }
}

/// Production diagnostics: read-only host probe, best-effort session-bus
/// addon probe, environment Wayland discovery, running-app door probe and the
/// real provider for opt-in `--online`.
pub async fn check(env: &Env, options: &Options) -> Report {
    let paths = match Paths::discover(env) {
        Ok(paths) => paths,
        Err(error) => return Report::new(vec![paths_failure(&error)]),
    };
    let system = addon_install::HostProbe;
    let provider = provider::provider();
    let addon_client = ZbusAddonClient::connect(ADDON_PROBE_TIMEOUT).await;
    let addon = match &addon_client {
        Ok(client) => AddonProbe::Client(client),
        Err(error) => AddonProbe::Unavailable(error.clone()),
    };
    let deps = DoctorDeps {
        system: &system,
        addon,
        provider: &provider,
        wayland: None,
        app: None,
    };
    check_paths(&paths, env, options, &deps).await
}

/// Same checks as [`check`] with explicit fakes for the host probe, addon
/// client, provider, Wayland capability and app status. Never starts the app,
/// never opens the network unless `options.online` is true and a key exists,
/// and never writes user state.
pub async fn check_with(env: &Env, options: &Options, deps: &DoctorDeps<'_>) -> Report {
    let paths = match Paths::discover(env) {
        Ok(paths) => paths,
        Err(error) => return Report::new(vec![paths_failure(&error)]),
    };
    check_paths(&paths, env, options, deps).await
}

async fn check_paths(paths: &Paths, env: &Env, options: &Options, deps: &DoctorDeps<'_>) -> Report {
    let (settings, config_warnings, config_error) = Settings::load_or_default(&paths.settings_file);
    let loaded = key::load(paths, env);

    let mut checks = vec![
        config_check(paths, &config_warnings, config_error.as_deref()),
        language_check(&settings),
        key_present_check(paths, &loaded, settings.engine),
        key_permissions_check(&loaded),
        key_online_check(options, &settings, &loaded, deps.provider).await,
    ];
    if settings.engine == Engine::Whisper {
        checks.push(local_model_check(paths, settings.whisper_model));
        checks.push(local_runtime_check(&settings));
    }

    #[cfg(not(windows))]
    {
        checks.extend(binary_checks(env, &settings));
        checks.push(keybinding_check(paths));
        let wayland = match &deps.wayland {
            Some(status) => status.clone(),
            None => discover_wayland_status(),
        };
        checks.push(wayland_check(&wayland));
        checks.extend(addon_checks(env, deps, &settings).await);
    }
    #[cfg(windows)]
    {
        checks.extend(windows_platform_checks());
    }

    let app = match &deps.app {
        Some(status) => status.clone(),
        None => probe_app(paths),
    };
    checks.push(app_check(&app));
    checks.push(media_ticket_check(
        paths,
        matches!(app, AppStatus::Running { .. }),
    ));
    checks.push(recovery_check(paths));
    checks.push(autostart_check(env, &settings));

    checks.push(spool_check(paths));
    checks.push(history_check(paths));

    let mut report = Report::new(checks);
    if let Some(secret) = loaded.key.as_ref().map(ApiKey::expose) {
        report.redact(secret);
    }
    report
}

fn paths_failure(error: &crate::paths::PathsError) -> Check {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    Check::fail(
        ids::PATHS,
        format!("cannot resolve Warp Scribe's directories: {error}"),
        format!("set {home} to your home directory and re-run `warp-scribe-cli doctor`"),
    )
}

fn config_check(paths: &Paths, warnings: &[String], error: Option<&str>) -> Check {
    if let Some(error) = error {
        return Check::fail(
            ids::CONFIG,
            format!("config error: {}", clean(error, MAX_DETAIL)),
            format!(
                "fix the settings file at {}; doctor never rewrites it",
                paths.settings_file.display()
            ),
        );
    }
    if !warnings.is_empty() {
        let joined = warnings
            .iter()
            .map(|warning| clean(warning, MAX_DETAIL))
            .collect::<Vec<_>>()
            .join("; ");
        let hint = config_warning_hint(paths, warnings);
        return Check::warn(
            ids::CONFIG,
            format!("config parsed with warnings: {joined}"),
            hint,
        );
    }
    Check::ok(
        ids::CONFIG,
        format!("config parsed ({})", paths.settings_file.display()),
        format!(
            "edit {} in Warp Scribe settings to change dictation options",
            paths.settings_file.display()
        ),
    )
}

#[cfg(not(windows))]
fn config_warning_hint(paths: &Paths, warnings: &[String]) -> String {
    if warnings.iter().any(|warning| warning.contains("0600")) {
        format!(
            "chmod 600 {} so it is not group/other readable",
            paths.settings_file.display()
        )
    } else {
        "fix the values named above; Warp Scribe clamps unsafe values to their limits".to_string()
    }
}

#[cfg(windows)]
fn config_warning_hint(paths: &Paths, warnings: &[String]) -> String {
    if warnings
        .iter()
        .any(|warning| warning.contains("owner-only") || warning.contains("ACL"))
    {
        format!(
            "re-save the settings in Warp Scribe so {} gets an owner-only ACL; doctor never rewrites the file",
            paths.settings_file.display()
        )
    } else {
        "fix the values named above; Warp Scribe clamps unsafe values to their limits".to_string()
    }
}

fn language_check(settings: &Settings) -> Check {
    let key = match settings.engine {
        Engine::ElevenLabs => "language",
        Engine::Whisper => "whisper_language",
    };
    match crate::settings::validate_language(settings.active_language()) {
        Ok(code) => Check::ok(
            ids::LANGUAGE,
            format!("language: {code}"),
            format!(
                "`{key}` is used by the selected engine; set `auto` or a 2-3 letter code in Warp Scribe settings; doctor never rewrites settings"
            ),
        ),
        Err(error) => Check::warn(
            ids::LANGUAGE,
            format!("invalid {key} setting: {}", clean(&error, MAX_DETAIL)),
            format!(
                "set `{key}` to `auto` or a 2-3 letter code (for example `tr`) in Warp Scribe settings; the app may reject the current value and doctor never edits the file"
            ),
        ),
    }
}

fn key_present_check(paths: &Paths, loaded: &LoadedKey, engine: Engine) -> Check {
    match (&loaded.key, loaded.source_line()) {
        (Some(_), Some(source)) => Check::ok(
            ids::KEY_PRESENT,
            format!("API key present ({source})"),
            "the key value is never printed; rotate it in the ElevenLabs dashboard if it leaked",
        ),
        _ if engine == Engine::Whisper => Check::ok(
            ids::KEY_PRESENT,
            "no ElevenLabs API key found; the local Whisper engine does not need one",
            "local dictation never calls the cloud; add a key only if you switch the engine back to ElevenLabs",
        ),
        _ => Check::fail(
            ids::KEY_PRESENT,
            "no ElevenLabs API key found",
            missing_key_hint(paths),
        ),
    }
}

/// The local engine's selected model check: presence, size and checksum.
fn local_model_check(paths: &Paths, model: crate::whisper::WhisperModel) -> Check {
    use crate::whisper::{ModelState, model_state_for};

    let model_dir = paths.models_dir.display().to_string();
    let name = model.display_name();
    let file = model.file_name();
    let size = model.size();
    let sha256 = model.sha256();
    match model_state_for(&paths.models_dir, model) {
        ModelState::Ready { path, size } => Check::ok(
            ids::LOCAL_MODEL,
            format!(
                "{name} model ready ({} bytes, SHA-256 verified; {})",
                size,
                path.display()
            ),
            "local dictation runs in-process on this machine and never sends audio to the network",
        ),
        ModelState::Missing => Check::fail(
            ids::LOCAL_MODEL,
            format!("{name} model not found in {model_dir}"),
            format!(
                "download it in Warp Scribe Settings → Dictation, or place {file} ({size} bytes, SHA-256 {sha256}) in {model_dir}; doctor never downloads it"
            ),
        ),
        ModelState::Downloading { downloaded, total } => Check::warn(
            ids::LOCAL_MODEL,
            format!(
                "{name} model download is in progress ({} of {} bytes)",
                downloaded, total
            ),
            format!(
                "wait for the download in Warp Scribe Settings → Dictation to finish; the pinned file is {file} ({size} bytes)"
            ),
        ),
        ModelState::Invalid { path, reason } => Check::fail(
            ids::LOCAL_MODEL,
            format!(
                "{name} model file {} is not the pinned model: {}",
                path.display(),
                clean(&reason, MAX_DETAIL)
            ),
            format!(
                "download it again in Warp Scribe Settings → Dictation; the pinned {file} is {size} bytes with SHA-256 {sha256}"
            ),
        ),
    }
}

/// The local engine's configured runtime summary.
fn local_runtime_check(settings: &Settings) -> Check {
    use crate::whisper::{VULKAN_AVAILABLE, WhisperConfig};

    let cpus = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(0);
    let config = WhisperConfig::from_settings(settings);
    let threads = config.resolved_threads();
    let threads_label = if config.threads.is_some() {
        format!("{threads} configured")
    } else {
        format!("{threads} automatic")
    };
    let device = match config.device {
        crate::whisper::WhisperDevice::Cpu => "CPU".to_string(),
        crate::whisper::WhisperDevice::Vulkan if VULKAN_AVAILABLE => {
            "Vulkan GPU (CPU fallback available)".to_string()
        }
        crate::whisper::WhisperDevice::Vulkan => {
            "CPU (Vulkan requested, but this build has no Vulkan backend)".to_string()
        }
    };
    let cpu = cpu_model_name();
    let message = match cpu {
        Some(name) => format!(
            "local Whisper engine: {} on {name}; {threads_label} worker thread(s) of {cpus} logical CPU(s); {device}; final beam {}; short-audio encoder window {}",
            config.model.display_name(),
            config.beam,
            if config.adaptive_audio_ctx {
                "adaptive"
            } else {
                "full 30 s"
            }
        ),
        None => format!(
            "local Whisper engine: {} with {threads_label} worker thread(s) of {cpus} logical CPU(s); {device}; final beam {}; short-audio encoder window {}",
            config.model.display_name(),
            config.beam,
            if config.adaptive_audio_ctx {
                "adaptive"
            } else {
                "full 30 s"
            }
        ),
    };
    Check::ok(
        ids::LOCAL_RUNTIME,
        message,
        "these values come from the whisper_model, whisper_threads, whisper_beam, whisper_adaptive_audio_ctx and whisper_device settings; live previews stay at beam 1 with temperature 0",
    )
}

/// Best-effort CPU model name for the local runtime check (Linux /proc).
fn cpu_model_name() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let info = fs::read_to_string("/proc/cpuinfo").ok()?;
        info.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "model name" && !value.trim().is_empty())
                .then(|| value.trim().to_string())
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(not(windows))]
fn missing_key_hint(paths: &Paths) -> String {
    format!(
        "set ELEVENLABS_API_KEY or save the key at {} with mode 600; the key value is never printed",
        paths.key_file.display()
    )
}

#[cfg(windows)]
fn missing_key_hint(paths: &Paths) -> String {
    format!(
        "set ELEVENLABS_API_KEY or save the key in Warp Scribe settings; on Windows it is stored as a DPAPI-protected current-user blob with an owner-only ACL at {}; the key value is never printed",
        paths.key_file.display()
    )
}

#[cfg(not(windows))]
fn key_permissions_check(loaded: &LoadedKey) -> Check {
    if loaded.source == Some(KeySource::Env) {
        return Check::ok(
            ids::KEY_PERMISSIONS,
            "the key comes from ELEVENLABS_API_KEY; there is no key file to check",
            "keep the variable out of shell history and out of inherited environments when possible",
        );
    }
    if loaded.warnings.is_empty() {
        return if loaded.key.is_some() {
            Check::ok(
                ids::KEY_PERMISSIONS,
                "the key file is private (mode 0600 or better)",
                "no action needed",
            )
        } else {
            Check::ok(
                ids::KEY_PERMISSIONS,
                "no key file to check",
                "add a key to enable dictation",
            )
        };
    }
    let joined = loaded
        .warnings
        .iter()
        .map(|warning| clean(warning, MAX_DETAIL))
        .collect::<Vec<_>>()
        .join("; ");
    let hint = loaded
        .warnings
        .iter()
        .find(|warning| warning.contains("0600"))
        .and_then(|warning| warning.split(": ").next())
        .map(|path| format!("chmod 600 {path}"))
        .unwrap_or_else(|| {
            "fix the file named above, then re-run `warp-scribe-cli doctor`".to_string()
        });
    Check::warn(
        ids::KEY_PERMISSIONS,
        format!("key file permission problem: {joined}"),
        hint,
    )
}

#[cfg(windows)]
fn key_permissions_check(loaded: &LoadedKey) -> Check {
    if loaded.source == Some(KeySource::Env) {
        return Check::ok(
            ids::KEY_PERMISSIONS,
            "the key comes from ELEVENLABS_API_KEY; there is no key file to check",
            "keep the variable out of shell history and out of inherited environments when possible",
        );
    }
    if loaded.warnings.is_empty() {
        return if loaded.key.is_some() {
            Check::ok(
                ids::KEY_PERMISSIONS,
                "the key file is protected with Windows DPAPI for this user and an owner-only ACL",
                "no action needed; doctor never prints or logs the key (it decrypts in memory only to report whether the key loads)",
            )
        } else {
            Check::ok(
                ids::KEY_PERMISSIONS,
                "no key file to check",
                "add a key to enable dictation",
            )
        };
    }
    let joined = loaded
        .warnings
        .iter()
        .map(|warning| clean(warning, MAX_DETAIL))
        .collect::<Vec<_>>()
        .join("; ");
    let acl_problem = loaded
        .warnings
        .iter()
        .any(|warning| warning.contains("owner-only") || warning.contains("ACL"));
    let hint = if acl_problem {
        "re-save the key in Warp Scribe settings so the key file gets an owner-only ACL; doctor never rewrites it".to_string()
    } else {
        "re-save the key in Warp Scribe settings; the key file must be a DPAPI-protected blob for this Windows user (a plaintext, corrupt or foreign-user file is refused); doctor never rewrites it".to_string()
    };
    Check::warn(
        ids::KEY_PERMISSIONS,
        format!("key file protection problem: {joined}"),
        hint,
    )
}

async fn key_online_check(
    options: &Options,
    settings: &Settings,
    loaded: &LoadedKey,
    provider: &dyn TranscriptionProvider,
) -> Check {
    if !options.online {
        return Check::ok(
            ids::KEY_ONLINE,
            "check skipped (offline)",
            "run `warp-scribe-cli doctor --online` to verify the key with a realtime handshake; no audio is uploaded",
        );
    }
    let Some(key) = loaded.key.as_ref() else {
        return Check::ok(
            ids::KEY_ONLINE,
            "check skipped (no key)",
            "add a key first; an offline run cannot verify one",
        );
    };
    let live_options = LiveOptions::from_settings(settings);
    match provider.verify_key(&live_options, Some(key)).await {
        Ok(verified) => Check::ok(
            ids::KEY_ONLINE,
            format!(
                "API key accepted (realtime handshake; model {}; no audio was uploaded)",
                verified.model
            ),
            "no action needed; the handshake waits for session_started and closes without sending audio",
        ),
        Err(error) => {
            let hint = online_failure_hint(&error);
            Check::fail(
                ids::KEY_ONLINE,
                format!(
                    "online key check failed: {}",
                    clean(&error.to_string(), MAX_DETAIL)
                ),
                hint,
            )
        }
    }
}

fn online_failure_hint(error: &ProviderError) -> String {
    match error {
        ProviderError::Server(server) => match server.code.as_str() {
            "auth_error" => {
                "the key was rejected; check it in the ElevenLabs dashboard and update it in Warp Scribe settings or ELEVENLABS_API_KEY".to_string()
            }
            "quota_exceeded" => {
                "check the ElevenLabs plan or billing; the verification handshake uploads no audio"
                    .to_string()
            }
            "unaccepted_terms" => {
                "accept the ElevenLabs terms in the dashboard, then run `warp-scribe-cli doctor --online` again"
                    .to_string()
            }
            "rate_limited" => "wait a few seconds and retry; no audio was uploaded".to_string(),
            "resource_exhausted" => "retry shortly; ElevenLabs has no capacity right now".to_string(),
            _ => "check the key, model and account in the ElevenLabs dashboard, then retry"
                .to_string(),
        },
        ProviderError::Handshake { status, message } => {
            let lower = message.to_ascii_lowercase();
            if matches!(status, 401 | 403) {
                "the key was rejected; check it in the ElevenLabs dashboard and update it in Warp Scribe settings or ELEVENLABS_API_KEY".to_string()
            } else if matches!(status, 404 | 422)
                || (*status == 400 && lower.contains("model"))
            {
                "the configured model is not available to this account; choose a supported model in Warp Scribe settings or let the fallback model be used".to_string()
            } else if matches!(status, 402 | 429) {
                "the account cannot start a session right now (quota or rate limit); check the ElevenLabs plan/billing or retry shortly".to_string()
            } else {
                "check the key, model and account in the ElevenLabs dashboard; the handshake uploads no audio"
                    .to_string()
            }
        }
        ProviderError::Connect(_) | ProviderError::Transport(_) => {
            "check the network connection and retry; the handshake uploads no audio".to_string()
        }
        ProviderError::Url(_) | ProviderError::Protocol(_) => {
            "choose a supported model/language in settings and retry; if it persists this is a Warp Scribe bug"
                .to_string()
        }
        ProviderError::Local(_) => {
            "the local Whisper engine could not run; download the model in Settings and retry"
                .to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers and capture/clipboard/keybinding checks
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn windows_platform_checks() -> Vec<Check> {
    vec![
        wasapi_capture_check(),
        foreground_input_check(),
        no_old_app_import_check(),
    ]
}

/// Windows audio: the build carries the native WASAPI capture path. Doctor is
/// read-only and must not open the microphone or claim a live device proof.
#[cfg(windows)]
fn wasapi_capture_check() -> Check {
    Check::ok(
        ids::WASAPI_CAPTURE,
        "Windows WASAPI capture is built in (16 kHz mono PCM); doctor does not open, record or otherwise test the microphone",
        "allow microphone access for desktop apps in Windows Settings > Privacy & security > Microphone, then run a test take in Warp Scribe; real devices, device loss and Bluetooth remain owner-assisted live checks",
    )
}

/// Windows input: low-level dictation shortcut hook (Right Alt by default) plus guarded Unicode insertion,
/// with the non-injectable target safety boundary. Doctor never installs a
/// hook or sends input; live hook behavior remains an owner-assisted check.
#[cfg(windows)]
fn foreground_input_check() -> Check {
    Check::ok(
        ids::FOREGROUND_INPUT,
        "Windows foreground input uses the native low-level dictation shortcut hook (Right Alt by default) and guarded Unicode insertion; elevated/UIPI targets and Warp Scribe's own windows are never injection targets, and a refusal copies to the clipboard once without a synthetic paste chord",
        "live hook behavior, AltGr chords and elevated/UIPI targets need an owner-assisted desktop check; doctor never installs a hook, injects input or touches the clipboard",
    )
}

/// The no-import rule is a security property of the Windows port: only Warp
/// Scribe's own data tree is consulted, never the old app's files.
#[cfg(windows)]
fn no_old_app_import_check() -> Check {
    Check::ok(
        ids::NO_OLD_APP_IMPORT,
        "no old-app import: Warp Scribe reads only its own %USERPROFILE%\\.warp\\scribe settings, key and history",
        "nothing to migrate; old omarchy-scribe or elevenlabs files are never read, copied or modified, and doctor never writes user state",
    )
}

#[cfg(not(windows))]
fn binary_checks(env: &Env, settings: &Settings) -> Vec<Check> {
    let mut checks = Vec::new();
    checks.push(binary_check(
        env,
        "pw-record",
        ids::BIN_PW_RECORD,
        Level::Fail,
        "audio capture needs PipeWire's `pw-record`",
        "install PipeWire tools so `pw-record` is on PATH for the app's environment",
        "no action needed; `pw-record` provides the capture stream",
    ));
    let play_level = if settings.tones {
        Level::Warn
    } else {
        Level::Ok
    };
    checks.push(binary_check_with_level(
        env,
        "pw-play",
        ids::BIN_PW_PLAY,
        play_level,
        "tone cues need PipeWire's `pw-play`",
        "install PipeWire tools or turn tones off in Warp Scribe settings",
        "no action needed; `pw-play` can play the tone cues",
    ));
    let copy_level = if settings.inject == InjectMode::Live {
        Level::Warn
    } else {
        Level::Fail
    };
    checks.push(binary_check_with_level(
        env,
        "wl-copy",
        ids::BIN_WL_COPY,
        copy_level,
        "the clipboard-only fallback needs `wl-copy`",
        "install `wl-clipboard` so transcripts can be copied to the Wayland clipboard",
        "no action needed; `wl-copy` serves the clipboard-only fallback",
    ));
    checks.push(binary_check_with_level(
        env,
        "wl-paste",
        ids::BIN_WL_PASTE,
        Level::Warn,
        "`wl-paste` is only for the disabled guarded-paste/restore seam and is not used under the T06 clipboard-only route",
        "It is optional: v0.1 never pastes or restores the clipboard, so copying with `wl-copy` and manual paste work without it",
        "informational only: T06 Option A is clipboard-only, so `wl-paste` is not used for paste or restore in v0.1",
    ));
    checks
}

#[cfg(not(windows))]
fn binary_check(
    env: &Env,
    program: &str,
    id: &'static str,
    missing_level: Level,
    purpose: &str,
    install_hint: &str,
    ok_hint: &str,
) -> Check {
    binary_check_with_level(
        env,
        program,
        id,
        missing_level,
        purpose,
        install_hint,
        ok_hint,
    )
}

#[cfg(not(windows))]
fn binary_check_with_level(
    env: &Env,
    program: &str,
    id: &'static str,
    missing_level: Level,
    purpose: &str,
    install_hint: &str,
    ok_hint: &str,
) -> Check {
    match find_on_path(env, program) {
        Some(path) => Check::ok(
            id,
            format!("`{program}` found at {}", path.display()),
            ok_hint,
        ),
        None => Check::new(
            id,
            missing_level,
            format!("`{program}` is not on PATH"),
            format!("{purpose}. {install_hint}."),
        ),
    }
}

#[cfg(not(windows))]
fn find_on_path(env: &Env, program: &str) -> Option<std::path::PathBuf> {
    let path = env.get("PATH")?;
    std::env::split_paths(path)
        .map(|directory| directory.join(program))
        .find(|candidate| is_executable(candidate))
}

#[cfg(all(unix, not(windows)))]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(all(not(unix), not(windows)))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(not(windows))]
fn keybinding_check(paths: &Paths) -> Check {
    let path = &paths.hyprland_snippet_file;
    match fs::read_to_string(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Check::warn(
            ids::KEYBINDING,
            format!(
                "no generated dictation shortcut snippet at {}",
                path.display()
            ),
            format!(
                "run first-run setup in Warp Scribe to generate the snippet for the selected shortcut, then add this load line to your own Hyprland config: {}; the app never edits your compositor config",
                snippet::HYPRLAND_LOAD_LINE
            ),
        ),
        Err(error) => Check::warn(
            ids::KEYBINDING,
            format!(
                "cannot read the keybinding snippet at {}: {error}",
                path.display()
            ),
            "regenerate it in Warp Scribe onboarding/settings for the selected shortcut; doctor never writes it",
        ),
        Ok(text) if text.contains("warp-scribe-cli") && text.contains("hl.bind") => Check::ok(
            ids::KEYBINDING,
            format!(
                "generated dictation shortcut snippet present at {}",
                path.display()
            ),
            format!(
                "make sure your compositor config loads it with this line (owner-added, never edited by the app): {}",
                snippet::HYPRLAND_LOAD_LINE
            ),
        ),
        Ok(_) => Check::warn(
            ids::KEYBINDING,
            format!(
                "the keybinding snippet at {} looks incomplete",
                path.display()
            ),
            "regenerate it in Warp Scribe first-run setup/settings, then add the load line shown there yourself",
        ),
    }
}

#[cfg(not(windows))]
fn discover_wayland_status() -> WaylandStatus {
    #[cfg(target_os = "linux")]
    {
        match crate::paste_fallback::discover_wayland_protocols() {
            Ok(globals) => {
                let missing = crate::paste_fallback::missing_protocols(
                    globals.iter().map(|(name, _)| name.as_str()),
                );
                WaylandStatus::Available { missing }
            }
            Err(error) => WaylandStatus::Unavailable(error.to_string()),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        WaylandStatus::Unavailable(
            "Wayland protocol discovery is only available on Linux".to_string(),
        )
    }
}

#[cfg(not(windows))]
fn wayland_check(status: &WaylandStatus) -> Check {
    match status {
        WaylandStatus::Available { missing } if missing.is_empty() => Check::ok(
            ids::WAYLAND_PROTOCOLS,
            "Wayland protocols advertised: wl_seat, wlr foreign-toplevel and virtual-keyboard are available; guarded paste is disabled and no-context fallback stays clipboard-only",
            "T06's owner-approved fallback is clipboard-only, so no synthetic paste is sent",
        ),
        WaylandStatus::Available { missing } => Check::warn(
            ids::WAYLAND_PROTOCOLS,
            format!(
                "Wayland protocols missing from this compositor: {}; guarded paste stays unavailable and no-context fallback is clipboard-only",
                missing.join(", ")
            ),
            "live typing does not need these protocols; the fallback copies the transcript for manual paste",
        ),
        WaylandStatus::Unavailable(reason) => Check::warn(
            ids::WAYLAND_PROTOCOLS,
            format!(
                "cannot check Wayland protocol capability: {}; no-context fallback remains clipboard-only",
                clean(reason, MAX_DETAIL)
            ),
            "run inside a Wayland session to inspect protocols; live typing and the clipboard-only fallback do not depend on them",
        ),
    }
}

// ---------------------------------------------------------------------------
// fcitx5 / addon / token probe / T06 fallback
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
fn severity_for_live(inject: InjectMode) -> Level {
    if inject == InjectMode::Live {
        Level::Fail
    } else {
        Level::Warn
    }
}

#[cfg(not(windows))]
async fn addon_checks(env: &Env, deps: &DoctorDeps<'_>, settings: &Settings) -> Vec<Check> {
    match addon_install::addon_status(env, deps.system) {
        Err(error) => vec![
            Check::new(
                ids::FCITX5_SERVICE,
                severity_for_live(settings.inject),
                format!(
                    "cannot inspect x11/fcitx5 addon state: {}",
                    clean(&error.to_string(), MAX_DETAIL)
                ),
                "check HOME/XDG permissions and run `warp-scribe-cli addon status`; doctor never writes files",
            ),
            inject_fallback_check(settings, None),
        ],
        Ok(report) => {
            let mut checks = vec![
                fcitx5_check(&report, settings),
                addon_loader_check(&report),
                addon_loaded_check(&report, settings),
            ];
            if report.loaded {
                checks.push(addon_probe_check(&deps.addon, settings).await);
            } else {
                checks.push(Check::ok(
                    ids::ADDON_PROBE,
                    "focus-token probe skipped (the addon is not loaded)",
                    "fix the addon/fcitx5 checks above first; live typing needs the addon loaded",
                ));
            }
            checks.push(inject_fallback_check(settings, Some(&report)));
            checks
        }
    }
}

#[cfg(not(windows))]
fn fcitx5_check(report: &AddonStatusReport, settings: &Settings) -> Check {
    if report.fcitx5_running {
        let pid = report
            .fcitx5_pid
            .map(|pid| format!("pid {pid}"))
            .unwrap_or_else(|| "running".to_string());
        Check::ok(
            ids::FCITX5_SERVICE,
            format!("fcitx5 is running ({pid})"),
            "no action needed; the addon is served by the running fcitx5 process",
        )
    } else {
        Check::new(
            ids::FCITX5_SERVICE,
            severity_for_live(settings.inject),
            "fcitx5 is not running",
            "start fcitx5, then make sure the Warp Scribe addon is installed and loaded (`warp-scribe-cli addon status`); the clipboard-only fallback still copies when fcitx5 is unavailable",
        )
    }
}

#[cfg(not(windows))]
fn addon_loader_check(report: &AddonStatusReport) -> Check {
    match &report.route {
        LoaderRoute::SystemdUser { unit, .. } => {
            if report.loader_configured {
                Check::ok(
                    ids::ADDON_LOADER,
                    format!("systemd user loader drop-in is present and current for {unit}"),
                    report
                        .drop_in_path
                        .as_ref()
                        .map(|path| format!("no action needed; loader drop-in: {}", path.display()))
                        .unwrap_or_else(|| "no action needed".to_string()),
                )
            } else {
                let path = report
                    .drop_in_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "the user drop-in path".to_string());
                Check::warn(
                    ids::ADDON_LOADER,
                    format!("systemd user loader drop-in for {unit} is missing or stale ({path})"),
                    "run `warp-scribe-cli addon install` to write the user drop-in, then restart fcitx5 yourself; the app never restarts it",
                )
            }
        }
        LoaderRoute::Unavailable { reason } => {
            let manual = report
                .manual_steps
                .iter()
                .find(|step| step.contains("FCITX_ADDON_DIRS"))
                .or_else(|| report.manual_steps.first())
                .map(|step| clean(step, 260))
                .unwrap_or_else(|| {
                    "see `warp-scribe-cli addon status` for the manual steps".to_string()
                });
            Check::warn(
                ids::ADDON_LOADER,
                format!(
                    "systemd user loader route is unavailable: {}; the addon is not loaded",
                    clean(reason, MAX_DETAIL)
                ),
                format!(
                    "manual fallback (owner action): {manual}; restart fcitx5 yourself; the app never writes system dirs or restarts it"
                ),
            )
        }
    }
}

#[cfg(not(windows))]
fn addon_loaded_check(report: &AddonStatusReport, settings: &Settings) -> Check {
    if report.loaded {
        return Check::ok(
            ids::ADDON_LOADED,
            "the Warp Scribe fcitx5 addon is loaded by the running fcitx5",
            "no action needed; restart fcitx5 yourself only after an addon update, never because of doctor",
        );
    }
    let level = severity_for_live(settings.inject);
    if !report.installed {
        return Check::new(
            ids::ADDON_LOADED,
            level,
            format!(
                "the Warp Scribe fcitx5 addon is not installed (library_installed={}, conf_installed={})",
                report.library_installed, report.conf_installed
            ),
            "run `warp-scribe-cli addon install` (user-owned files only); it prints manual fallback steps when no user systemd route is available",
        );
    }
    if report.restart_needed {
        let unit = report
            .unit
            .as_deref()
            .map(|unit| format!(" (unit {unit})"))
            .unwrap_or_default();
        return Check::new(
            ids::ADDON_LOADED,
            level,
            format!(
                "the addon is installed and configured but the running fcitx5 has not loaded it yet{unit}"
            ),
            "restart fcitx5 yourself so it loads the addon; the app never restarts fcitx5",
        );
    }
    if report.fcitx5_running {
        if !report.loader_configured {
            return Check::new(
                ids::ADDON_LOADED,
                level,
                "the addon is installed but the running fcitx5 has no configured user loader for it",
                "run `warp-scribe-cli addon install` to configure the user loader, then restart fcitx5 yourself; if the route is unavailable use the manual steps in `warp-scribe-cli addon status`",
            );
        }
        return Check::new(
            ids::ADDON_LOADED,
            level,
            "the addon is installed but not loaded by the running fcitx5",
            "restart fcitx5 yourself and re-run doctor; the app never restarts fcitx5",
        );
    }
    Check::new(
        ids::ADDON_LOADED,
        level,
        "fcitx5 is not running, so the addon cannot be loaded",
        "start fcitx5 and re-run doctor; the addon files are installed but unloaded",
    )
}

#[cfg(not(windows))]
async fn addon_probe_check(addon: &AddonProbe<'_>, settings: &Settings) -> Check {
    let client = match addon {
        AddonProbe::Client(client) => *client,
        AddonProbe::Unavailable(error) => {
            return addon_error_check(error, settings.inject);
        }
    };
    match client.probe().await {
        Err(error) => addon_error_check(&error, settings.inject),
        Ok(()) => match client.focus_token().await {
            Ok(token) if token.is_empty() => Check::warn(
                ids::ADDON_PROBE,
                "the addon is loaded but no focused text input is available (empty/stale focus token)",
                "click into a text field and re-run `warp-scribe-cli doctor`; no-context fallback is clipboard-only",
            ),
            Ok(_) => Check::ok(
                ids::ADDON_PROBE,
                "the addon answered the focus probe (focused input context has a fresh token)",
                "no action needed; live typing uses the token-checked commit and refuses stale tokens",
            ),
            Err(error) => addon_error_check(&error, settings.inject),
        },
    }
}

#[cfg(not(windows))]
fn addon_error_check(error: &AddonError, inject: InjectMode) -> Check {
    match error {
        AddonError::FocusLost => Check::warn(
            ids::ADDON_PROBE,
            "the addon is loaded but no focused text input is available (empty/stale focus token)",
            "click into a text field and re-run doctor; no-context fallback is clipboard-only",
        ),
        AddonError::AddonMissing(detail) => Check::new(
            ids::ADDON_PROBE,
            severity_for_live(inject),
            format!(
                "the Warp Scribe addon did not answer on D-Bus: {}",
                clean(detail, MAX_DETAIL)
            ),
            "install the addon with `warp-scribe-cli addon install`, then restart fcitx5 yourself; the app never restarts it",
        ),
        AddonError::FcitxDown(detail) => Check::new(
            ids::ADDON_PROBE,
            severity_for_live(inject),
            format!(
                "fcitx5 is not reachable on the session D-Bus: {}",
                clean(detail, MAX_DETAIL)
            ),
            "start fcitx5 in this session and check DBUS_SESSION_BUS_ADDRESS; the addon probe needs the user's session bus",
        ),
        AddonError::Timeout(timeout) => Check::new(
            ids::ADDON_PROBE,
            severity_for_live(inject),
            format!("the addon probe timed out after {timeout:?}"),
            "restart fcitx5 yourself and re-run doctor; the app never restarts fcitx5",
        ),
        AddonError::Failed(detail) => Check::new(
            ids::ADDON_PROBE,
            severity_for_live(inject),
            format!("the addon probe failed: {}", clean(detail, MAX_DETAIL)),
            "restart fcitx5 yourself and re-run doctor; check `warp-scribe-cli addon status`",
        ),
    }
}

#[cfg(not(windows))]
fn inject_fallback_check(settings: &Settings, report: Option<&AddonStatusReport>) -> Check {
    if settings.inject.is_copy_only() {
        let (message, hint) = if settings.inject == InjectMode::Overlay {
            (
                "inject = overlay: the finished transcript is copied to the clipboard once at stop; no addon, focus token or synthetic input is used",
                "overlay mode never inserts into an app; the interactive overlay offers Copy and New dictation",
            )
        } else {
            (
                "inject = clipboard: the finished transcript is copied to the clipboard once at stop; no addon, focus token or synthetic input is used",
                "clipboard mode never inserts into an app; no fcitx5 addon or focus token is needed",
            )
        };
        return Check::ok(ids::INJECT_FALLBACK, message, hint);
    }
    let fallback =
        "no-input-context fallback: clipboard-only (owner-approved T06 gate; no synthetic paste)";
    let live_needs_addon = settings.inject == InjectMode::Live
        && report
            .is_some_and(|report| !report.fcitx5_running || !report.installed || !report.loaded);
    if live_needs_addon {
        Check::warn(
            ids::INJECT_FALLBACK,
            format!("inject = live needs fcitx5 and the Warp Scribe addon; {fallback}"),
            "fix fcitx5/addon above or switch inject to auto; when insertion is unavailable the transcript is copied for manual paste",
        )
    } else {
        Check::ok(
            ids::INJECT_FALLBACK,
            fallback,
            "the T06 owner-approved option is clipboard-only; guarded generic paste is compiled behind its disabled seam and never called",
        )
    }
}

// ---------------------------------------------------------------------------
// Running app, spool and history
// ---------------------------------------------------------------------------

fn probe_app(paths: &Paths) -> AppStatus {
    let client = match DoorClient::from_paths(paths) {
        Ok(client) => client,
        Err(DoorError::NotRunning) => return AppStatus::NotRunning,
        Err(error) => return AppStatus::Error(error.to_string()),
    };
    match client.status() {
        Ok(response) if response.ok => match response.status {
            Some(status) => AppStatus::Running {
                phase: status.phase,
                model: status.model,
            },
            None => AppStatus::Error("the running app returned no status snapshot".to_string()),
        },
        Ok(response) => AppStatus::Error(
            response
                .error
                .unwrap_or_else(|| "the running app refused the status command".to_string()),
        ),
        Err(DoorError::NotRunning) => AppStatus::NotRunning,
        Err(error) => AppStatus::Error(error.to_string()),
    }
}

fn app_check(status: &AppStatus) -> Check {
    match status {
        AppStatus::Running { phase, model } => Check::ok(
            ids::APP,
            format!("the Warp Scribe app is running (phase {phase}, model {model})"),
            "no action needed; doctor read the live door and never launches or changes the app",
        ),
        AppStatus::NotRunning => Check::fail(
            ids::APP,
            "the Warp Scribe app is not running (no live door endpoint)",
            "start Warp Scribe from your launcher or `warp-scribe --background`; doctor never launches it",
        ),
        AppStatus::Error(message) => Check::fail(
            ids::APP,
            format!(
                "the Warp Scribe app endpoint exists but status failed: {}",
                clean(message, MAX_DETAIL)
            ),
            "restart Warp Scribe; a stale endpoint is retired by the app's next start and doctor never edits it",
        ),
    }
}

fn media_ticket_check(paths: &Paths, app_running: bool) -> Check {
    let path = &paths.media_pause_file;
    let readonly_note = if cfg!(windows) {
        "doctor never reads media sessions or resumes players"
    } else {
        "doctor never reads MPRIS or resumes players"
    };
    let text = match fs::read_to_string(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Check::ok(
                ids::MEDIA_TICKET,
                format!("media ticket: no players held ({})", path.display()),
                format!(
                    "when pause_media is on, a ticket records only players held during a take; {readonly_note}"
                ),
            );
        }
        Err(error) => {
            return Check::warn(
                ids::MEDIA_TICKET,
                format!(
                    "cannot read the media ticket at {}: {error}",
                    path.display()
                ),
                "check permissions; the app recovers held players on the next start and doctor never modifies the ticket",
            );
        }
        Ok(text) => text,
    };
    // Parse the public Ticket type directly instead of calling Media::ticket():
    // that method removes a corrupt/future ticket, and doctor is read-only.
    let ticket: MediaTicket = match serde_json::from_str(&text) {
        Ok(ticket) => ticket,
        Err(error) => {
            return Check::warn(
                ids::MEDIA_TICKET,
                format!(
                    "media ticket at {} is unreadable JSON (line {}, column {})",
                    path.display(),
                    error.line(),
                    error.column()
                ),
                "the app treats a corrupt ticket as absent and recovers players on start; doctor never removes it",
            );
        }
    };
    if ticket.version != TICKET_VERSION {
        return Check::warn(
            ids::MEDIA_TICKET,
            format!(
                "media ticket version {} is not supported (expected {TICKET_VERSION})",
                ticket.version
            ),
            "the app ignores/replaces a future-version ticket; doctor never modifies it",
        );
    }
    let summaries = ticket.summaries();
    if summaries.is_empty() {
        return Check::warn(
            ids::MEDIA_TICKET,
            "media ticket is present but holds no players (stale ticket)",
            "the app clears a stale ticket on start/stop; doctor never removes it",
        );
    }
    let detail = summaries
        .iter()
        .map(|player| format!("{} ({})", player.identity, player.mode))
        .collect::<Vec<_>>()
        .join(", ");
    if app_running {
        Check::ok(
            ids::MEDIA_TICKET,
            format!("media ticket holds {} player(s): {detail}", summaries.len()),
            "the running app resumes held players on take end or Resume media; doctor never touches players",
        )
    } else {
        Check::warn(
            ids::MEDIA_TICKET,
            format!(
                "media ticket holds {} player(s) while the app is not running: {detail}",
                summaries.len()
            ),
            "the app recovers held players on the next start; doctor never resumes them or rewrites the ticket",
        )
    }
}

fn recovery_check(paths: &Paths) -> Check {
    match recovery::newest_failed_take(&paths.recordings_dir) {
        Ok(None) => Check::ok(
            ids::RECOVERY,
            "recovery: no failed take is waiting for retry",
            format!(
                "a failed take is kept only when its WAV can be retried; prune uses {} days/{} and always keeps the newest failed take",
                recovery::PRUNE_MAX_AGE.as_secs() / 86_400,
                human_bytes(recovery::PRUNE_MAX_BYTES)
            ),
        ),
        Ok(Some(take)) => {
            let size = fs::metadata(&take.wav)
                .map(|metadata| human_bytes(metadata.len()))
                .unwrap_or_else(|_| "unknown size".to_string());
            Check::ok(
                ids::RECOVERY,
                format!(
                    "recovery: a failed take is ready for retry ({size}) at {}",
                    take.wav.display()
                ),
                "run `warp-scribe-cli retry-last` against the running app; the newest take is retried once and kept if it fails; doctor never deletes or retries it",
            )
        }
        Err(error) => Check::warn(
            ids::RECOVERY,
            format!("cannot inspect failed takes for recovery: {error}"),
            "check permissions on the recordings folder; nothing is retried or deleted by doctor",
        ),
    }
}

fn autostart_check(env: &Env, settings: &Settings) -> Check {
    let status = autostart::status(env);
    autostart_check_with_status(settings, &status)
}

#[cfg(not(windows))]
fn autostart_check_with_status(settings: &Settings, status: &autostart::AutostartStatus) -> Check {
    let entry = status
        .path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "no autostart directory (HOME/XDG_CONFIG_HOME unset)".to_string());
    if settings.start_at_login {
        if status.enabled() {
            Check::ok(
                ids::AUTOSTART,
                format!(
                    "autostart is enabled: the login entry launches with --background ({entry})"
                ),
                "no action needed; closing the main window leaves the tray app running",
            )
        } else if status.path.is_none() {
            Check::warn(
                ids::AUTOSTART,
                "start_at_login is on but no autostart directory is named by HOME/XDG_CONFIG_HOME",
                "set HOME (and optionally XDG_CONFIG_HOME) for the app's environment, then reopen Warp Scribe",
            )
        } else if status.installed {
            Check::warn(
                ids::AUTOSTART,
                format!(
                    "the autostart entry exists at {entry} but does not launch with --background"
                ),
                "turn start at login off and on in Warp Scribe settings to rewrite the entry; doctor never writes it",
            )
        } else {
            Check::warn(
                ids::AUTOSTART,
                format!("start_at_login is on but the autostart entry is missing ({entry})"),
                "restart Warp Scribe or toggle start at login in settings so the app writes the user entry; doctor never writes it",
            )
        }
    } else if status.installed {
        Check::warn(
            ids::AUTOSTART,
            format!("an autostart entry exists at {entry} while start_at_login is off"),
            "toggle start at login on and off in Warp Scribe settings to reconcile the entry; doctor never removes it",
        )
    } else {
        Check::ok(
            ids::AUTOSTART,
            "autostart is disabled (start_at_login=false; no login entry)",
            "turn on start at login in Warp Scribe settings to enable the --background login entry",
        )
    }
}

#[cfg(windows)]
fn autostart_check_with_status(settings: &Settings, status: &autostart::AutostartStatus) -> Check {
    let entry = status
        .path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "the HKCU Run value location is unavailable".to_string());
    if settings.start_at_login {
        if status.enabled() {
            Check::ok(
                ids::AUTOSTART,
                format!(
                    "autostart is enabled: the per-user HKCU Run value launches Warp Scribe with --background ({entry})"
                ),
                "no action needed; the current-user Run value starts the tray app at sign-in without administrator rights",
            )
        } else if status.path.is_none() {
            Check::warn(
                ids::AUTOSTART,
                "start_at_login is on but the per-user HKCU Run value location is unavailable",
                "restart Warp Scribe and reopen settings; doctor never writes the registry",
            )
        } else if status.installed {
            Check::warn(
                ids::AUTOSTART,
                format!(
                    "the HKCU Run value at {entry} exists but does not launch Warp Scribe with --background"
                ),
                "turn start at login off and on in Warp Scribe settings to rewrite the value; doctor never writes the registry",
            )
        } else {
            Check::warn(
                ids::AUTOSTART,
                format!(
                    "start_at_login is on but the per-user HKCU Run value is missing ({entry})"
                ),
                "restart Warp Scribe or toggle start at login in Warp Scribe settings so the app writes the per-user Run value; doctor never writes the registry",
            )
        }
    } else if status.installed {
        Check::warn(
            ids::AUTOSTART,
            format!("an HKCU Run value exists at {entry} while start_at_login is off"),
            "toggle start at login on and off in Warp Scribe settings to remove the value; doctor never writes the registry",
        )
    } else {
        Check::ok(
            ids::AUTOSTART,
            "autostart is disabled (start_at_login=false; no HKCU Run value for Warp Scribe)",
            "turn on start at login in Warp Scribe settings to enable the --background per-user Run value",
        )
    }
}

fn spool_check(paths: &Paths) -> Check {
    let dir = &paths.recordings_dir;
    match crate::spool::scan_recordings(dir) {
        Ok(recordings) => {
            let count = recordings.len();
            let bytes: u64 = recordings.iter().map(|recording| recording.size).sum();
            let waiting = recordings
                .iter()
                .filter(|recording| !recording.finished)
                .count();
            if count == 0 {
                return Check::ok(
                    ids::SPOOL,
                    format!("spool: empty at {} (0 takes, 0 B)", dir.display()),
                    "failed takes are kept here; `warp-scribe-cli retry-last` re-runs the newest",
                );
            }
            let detail = format!(
                "spool: {count} take(s), {} at {} ({waiting} waiting for retry)",
                human_bytes(bytes),
                dir.display()
            );
            #[cfg(windows)]
            if !crate::windows_support::has_owner_only_acl(dir, true) {
                return Check::warn(
                    ids::SPOOL,
                    format!("{detail}; the recordings folder ACL is not owner-only"),
                    "the app tightens the folder on its next recording; keep recordings private to your Windows account and never share this folder",
                );
            }
            if bytes > SPOOL_WARN_BYTES {
                Check::warn(
                    ids::SPOOL,
                    detail,
                    format!(
                        "run `warp-scribe-cli retry-last` for the newest take or delete old takes in {}; nothing is removed automatically by doctor",
                        dir.display()
                    ),
                )
            } else {
                Check::ok(
                    ids::SPOOL,
                    detail,
                    "failed takes stay here until retry-last or you delete them",
                )
            }
        }
        Err(error) => Check::warn(
            ids::SPOOL,
            format!("cannot read the spool directory {}: {error}", dir.display()),
            if cfg!(windows) {
                "check permissions on the recordings folder; it should have an owner-only ACL"
            } else {
                "check permissions on the recordings folder; it should be private (0700)"
            },
        ),
    }
}

fn history_check(paths: &Paths) -> Check {
    let path = &paths.history_file;
    let metadata = match fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Check::ok(
                ids::HISTORY,
                format!("history: empty (no dictations yet) at {}", path.display()),
                "history is enabled by default; `history = false` stops writing it",
            );
        }
        Err(error) => {
            return Check::warn(
                ids::HISTORY,
                format!("cannot read the history file {}: {error}", path.display()),
                if cfg!(windows) {
                    "check permissions on the data folder; it should be private to your Windows account"
                } else {
                    "check permissions on the data folder; it should be private (0700)"
                },
            );
        }
        Ok(metadata) => metadata,
    };
    #[cfg(windows)]
    let _ = metadata;
    match crate::history::inspect(path) {
        Ok(entries) => {
            let detail = format!(
                "history: {entries} entr{} at {}",
                if entries == 1 { "y" } else { "ies" },
                path.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = metadata.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Check::warn(
                        ids::HISTORY,
                        format!("{detail}; mode {mode:o} is readable by group/other"),
                        format!("chmod 600 {}", path.display()),
                    );
                }
            }
            #[cfg(windows)]
            if !crate::windows_support::has_owner_only_acl(path, false) {
                return Check::warn(
                    ids::HISTORY,
                    format!("{detail}; the ACL is not owner-only"),
                    "make one dictation with history enabled so the app rewrites the file privately, or remove the file; doctor never changes permissions",
                );
            }
            Check::ok(
                ids::HISTORY,
                detail,
                "history stays local; clear it from History or delete the file",
            )
        }
        Err(error) => Check::warn(
            ids::HISTORY,
            format!("history: {error}"),
            format!(
                "the app keeps an unreadable history as {}.bak and starts a new one; doctor does not modify or repair it",
                path.display()
            ),
        ),
    }
}

fn human_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn clean(text: &str, limit: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= limit {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(limit).collect();
        out.push('…');
        out
    }
}

fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "<redacted>")
    }
}

// ---------------------------------------------------------------------------
// Key verification: standalone `verify-key`, T30/T32 candidate helper
// ---------------------------------------------------------------------------

/// Result of `warp-scribe-cli verify-key`; warnings never change the exit
/// status and never contain the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyKeyReport {
    pub outcome: VerifyKeyOutcome,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyKeyOutcome {
    Valid { model: String },
    Refused { reason: String },
    NoKey,
    Error(String),
}

impl VerifyKeyReport {
    /// The single line `verify-key` prints; see [`VerifyKeyOutcome::line`].
    pub fn line(&self) -> String {
        self.outcome.line()
    }

    /// 0 only for a valid key; refusals, no-key and errors exit 1.
    pub fn exit_code(&self) -> u8 {
        self.outcome.exit_code()
    }
}

impl VerifyKeyOutcome {
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. })
    }

    /// The single line `verify-key` prints: `valid`, the refused reason, or a
    /// short diagnostic for no-key/error. Never contains the key.
    pub fn line(&self) -> String {
        match self {
            Self::Valid { .. } => "valid".to_string(),
            Self::Refused { reason } => reason.clone(),
            Self::NoKey => "no ElevenLabs API key configured".to_string(),
            Self::Error(message) => message.clone(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        u8::from(!self.is_valid())
    }
}

/// Production `verify-key`: resolve paths/settings/key, verify the current
/// key with the provider's realtime handshake, and never write anything.
pub fn run_verify_key(env: &Env) -> VerifyKeyReport {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => {
            let provider = provider::provider();
            runtime.block_on(verify_key_with(env, &provider))
        }
        Err(error) => VerifyKeyReport {
            outcome: VerifyKeyOutcome::Error(format!("cannot start the async runtime: {error}")),
            warnings: Vec::new(),
        },
    }
}

/// Verify the current stored/environment key with the given provider. Reads
/// settings, key file and environment; never writes them. Exposed for tests
/// and callers that already own a runtime.
pub async fn verify_key_with(env: &Env, provider: &dyn TranscriptionProvider) -> VerifyKeyReport {
    let paths = match Paths::discover(env) {
        Ok(paths) => paths,
        Err(error) => {
            return VerifyKeyReport {
                outcome: VerifyKeyOutcome::Error(error.to_string()),
                warnings: Vec::new(),
            };
        }
    };
    let (settings, mut warnings) = match Settings::load(&paths.settings_file) {
        Ok(loaded) => loaded,
        Err(error) => {
            return VerifyKeyReport {
                outcome: VerifyKeyOutcome::Error(error.to_string()),
                warnings: Vec::new(),
            };
        }
    };
    let loaded = key::load(&paths, env);
    warnings.extend(loaded.warnings.iter().cloned());
    let Some(key) = loaded.key else {
        return VerifyKeyReport {
            outcome: VerifyKeyOutcome::NoKey,
            warnings,
        };
    };
    let check = verify_with_provider(&LiveOptions::from_settings(&settings), &key, provider).await;
    let outcome = match check {
        KeyCheck::Valid { model } => VerifyKeyOutcome::Valid { model },
        KeyCheck::Refused { reason } => VerifyKeyOutcome::Refused { reason },
    };
    VerifyKeyReport { outcome, warnings }
}

/// Verify the current stored/environment key or an in-memory candidate key
/// without writing or logging it. This is the shared T30/T32 seam:
///
/// - `candidate = Some(value)`: verify that candidate (trimmed) with the free
///   realtime handshake. Nothing is saved; T30 calls this before replacing the
///   stored key.
/// - `candidate = None`: verify the current `ELEVENLABS_API_KEY` or private key
///   file through [`key::load`].
///
/// The current settings are loaded read-only only to build the realtime
/// `LiveOptions` (model/language/etc). The provider is injectable, so tests and
/// callers can fake the network; the returned type is the existing
/// [`KeyCheck`] (`Valid { model }` or `Refused { reason }`) and never contains
/// the key, even if a provider echoes it.
pub async fn verify_key_candidate(
    paths: &Paths,
    env: &Env,
    candidate: Option<&str>,
    provider: &dyn TranscriptionProvider,
) -> KeyCheck {
    let original = candidate;
    let key = match candidate {
        Some(value) => match ApiKey::new(value) {
            Some(key) => key,
            None => {
                return KeyCheck::Refused {
                    reason: "an API key cannot be empty".to_string(),
                };
            }
        },
        None => match key::load(paths, env).key {
            Some(key) => key,
            None => {
                return KeyCheck::Refused {
                    reason: "no ElevenLabs API key is configured".to_string(),
                };
            }
        },
    };
    let (settings, _, _) = Settings::load_or_default(&paths.settings_file);
    let mut check =
        verify_with_provider(&LiveOptions::from_settings(&settings), &key, provider).await;
    if let (Some(value), KeyCheck::Refused { reason }) = (original, &mut check) {
        let mut scrubbed = reason.clone();
        scrubbed = redact_secret(&scrubbed, value.trim());
        scrubbed = redact_secret(&scrubbed, value);
        *reason = scrubbed;
    }
    check
}

/// Convenience wrapper for callers verifying the current store/env key.
pub async fn verify_current_key(
    paths: &Paths,
    env: &Env,
    provider: &dyn TranscriptionProvider,
) -> KeyCheck {
    verify_key_candidate(paths, env, None, provider).await
}

/// Run `provider.verify_key` and return the existing `KeyCheck` shape with the
/// key scrubbed from any error sentence.
async fn verify_with_provider(
    options: &LiveOptions,
    key: &ApiKey,
    provider: &dyn TranscriptionProvider,
) -> KeyCheck {
    let secret = key.expose().to_string();
    match provider.verify_key(options, Some(key)).await {
        Ok(verified) => KeyCheck::Valid {
            model: verified.model,
        },
        Err(error) => KeyCheck::Refused {
            reason: redact_secret(&error.to_string(), &secret),
        },
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    const FAKE_KEY: &str = "fake-doctor-key-not-real";

    fn hkcu_status(installed: bool, background: bool) -> autostart::AutostartStatus {
        let command = "\"C:\\Program Files\\Warp Scribe\\warp-scribe.exe\" --background";
        autostart::AutostartStatus {
            path: Some(PathBuf::from(
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\WarpScribe",
            )),
            installed,
            background,
            exec: installed.then(|| {
                if background {
                    command.to_string()
                } else {
                    "\"C:\\Program Files\\Warp Scribe\\warp-scribe.exe\"".to_string()
                }
            }),
        }
    }

    #[test]
    fn autostart_check_uses_fake_hkcu_status_and_never_writes_the_registry() {
        let mut settings = Settings::default();
        assert!(settings.start_at_login);

        let enabled = autostart_check_with_status(&settings, &hkcu_status(true, true));
        assert_eq!(enabled.level, Level::Ok, "{}", enabled.message);
        assert!(
            enabled.message.contains("HKCU Run value"),
            "{}",
            enabled.message
        );
        assert!(
            enabled.message.contains("--background"),
            "{}",
            enabled.message
        );
        assert!(enabled.hint.contains("current-user"), "{}", enabled.hint);

        let stale = autostart_check_with_status(&settings, &hkcu_status(true, false));
        assert_eq!(stale.level, Level::Warn);
        assert!(
            stale.message.contains("does not launch"),
            "{}",
            stale.message
        );
        assert!(stale.hint.contains("doctor never writes the registry"));

        let missing = autostart_check_with_status(&settings, &hkcu_status(false, false));
        assert_eq!(missing.level, Level::Warn);
        assert!(missing.message.contains("missing"), "{}", missing.message);
        assert!(missing.hint.contains("doctor never writes the registry"));

        settings.start_at_login = false;
        let leftover = autostart_check_with_status(&settings, &hkcu_status(true, true));
        assert_eq!(leftover.level, Level::Warn);
        assert!(
            leftover.message.contains("while start_at_login is off"),
            "{}",
            leftover.message
        );
        assert!(leftover.hint.contains("doctor never writes the registry"));

        let disabled = autostart_check_with_status(&settings, &hkcu_status(false, false));
        assert_eq!(disabled.level, Level::Ok, "{}", disabled.message);
        assert!(
            disabled.message.contains("disabled"),
            "{}",
            disabled.message
        );
        assert!(disabled.message.contains("no HKCU Run value"));
    }

    #[test]
    fn windows_key_permissions_report_dpapi_and_acl_without_leaking_the_key() {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new([("HOME", home.path().to_string_lossy().into_owned())]);
        let paths = Paths::discover(&env).unwrap();
        crate::key::store(&paths, FAKE_KEY).unwrap();

        let loaded = crate::key::load(&paths, &env);
        let ok = key_permissions_check(&loaded);
        assert_eq!(ok.level, Level::Ok, "{}", ok.message);
        assert!(ok.message.contains("DPAPI"), "{}", ok.message);
        assert!(ok.message.contains("owner-only ACL"), "{}", ok.message);
        assert!(!format!("{ok:?}").contains(FAKE_KEY));

        // Loosen only this scratch key file: doctor must warn and point to a
        // re-save without echoing the secret.
        crate::windows_support::set_acl_sddl_for_test(&paths.key_file, "D:P(A;;FA;;;WD)").unwrap();
        let loaded = crate::key::load(&paths, &env);
        assert!(loaded.key.is_some(), "DPAPI plaintext still decrypts");
        let loose = key_permissions_check(&loaded);
        assert_eq!(loose.level, Level::Warn);
        assert!(loose.message.contains("owner-only"), "{}", loose.message);
        assert!(loose.hint.contains("re-save"), "{}", loose.hint);
        assert!(loose.hint.contains("ACL"), "{}", loose.hint);
        assert!(!format!("{loose:?}").contains(FAKE_KEY));

        // A plaintext file fails closed in key::load and doctor warns that it
        // must be DPAPI-protected, again without echoing its contents.
        fs::remove_file(&paths.key_file).unwrap();
        fs::write(&paths.key_file, format!("{FAKE_KEY}\n")).unwrap();
        let loaded = crate::key::load(&paths, &env);
        assert!(loaded.key.is_none());
        let plaintext = key_permissions_check(&loaded);
        assert_eq!(plaintext.level, Level::Warn);
        assert!(plaintext.hint.contains("DPAPI"), "{}", plaintext.hint);
        assert!(!format!("{plaintext:?}").contains(FAKE_KEY));
        assert!(!loaded.warnings.join(" ").contains(FAKE_KEY));
    }

    #[test]
    fn config_and_history_acl_warnings_are_reported_without_modifying_files() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::for_home(home.path());

        Settings::default().save(&paths.settings_file).unwrap();
        let (_, warnings, error) = Settings::load_or_default(&paths.settings_file);
        assert!(error.is_none(), "{error:?}");
        assert!(warnings.is_empty(), "{warnings:?}");
        crate::windows_support::set_acl_sddl_for_test(&paths.settings_file, "D:P(A;;FA;;;WD)")
            .unwrap();
        let (_, warnings, error) = Settings::load_or_default(&paths.settings_file);
        assert!(error.is_none(), "{error:?}");
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("owner-only")),
            "{warnings:?}"
        );
        let config = config_check(&paths, &warnings, error.as_deref());
        assert_eq!(config.level, Level::Warn, "{}", config.message);
        assert!(config.hint.contains("re-save"), "{}", config.hint);
        assert!(config.hint.contains("owner-only ACL"), "{}", config.hint);
        // Doctor only reads: the file is still there unchanged.
        assert!(paths.settings_file.exists());

        let (mut history, warnings) = crate::history::History::open(&paths.history_file);
        assert!(warnings.is_empty(), "{warnings:?}");
        history
            .append(crate::history::Entry::finished(
                "scribe_v3_live",
                "en",
                "sample history text",
                Duration::from_secs(1),
                crate::history::now_ms(),
            ))
            .unwrap();
        let ok = history_check(&paths);
        assert_eq!(ok.level, Level::Ok, "{}", ok.message);
        crate::windows_support::set_acl_sddl_for_test(&paths.history_file, "D:P(A;;FA;;;WD)")
            .unwrap();
        let warn = history_check(&paths);
        assert_eq!(warn.level, Level::Warn, "{}", warn.message);
        assert!(warn.message.contains("owner-only"), "{}", warn.message);
        assert!(warn.hint.contains("doctor never changes permissions"));
        assert!(paths.history_file.exists());
    }

    #[test]
    fn windows_platform_checks_are_informational_and_claim_no_live_hardware_proof() {
        let checks = windows_platform_checks();
        let wasapi = checks
            .iter()
            .find(|check| check.id == ids::WASAPI_CAPTURE)
            .expect("WASAPI check");
        assert_eq!(wasapi.level, Level::Ok);
        assert!(wasapi.message.contains("WASAPI"));
        assert!(
            wasapi.message.contains("doctor does not open"),
            "{}",
            wasapi.message
        );
        assert!(wasapi.hint.contains("owner-assisted"), "{}", wasapi.hint);

        let input = checks
            .iter()
            .find(|check| check.id == ids::FOREGROUND_INPUT)
            .expect("foreground input check");
        assert_eq!(input.level, Level::Ok);
        assert!(input.message.contains("elevated/UIPI"), "{}", input.message);
        assert!(input.message.contains("never injection targets"));
        assert!(input.message.contains("without a synthetic paste chord"));
        assert!(input.hint.contains("never installs a hook"));

        let import = checks
            .iter()
            .find(|check| check.id == ids::NO_OLD_APP_IMPORT)
            .expect("no-import check");
        assert_eq!(import.level, Level::Ok);
        assert!(import.message.contains("no old-app import"));
        assert!(import.hint.contains("never read, copied or modified"));

        // Linux-only ids must not appear in the Windows platform set.
        for linux_only in [
            ids::BIN_PW_RECORD,
            ids::BIN_PW_PLAY,
            ids::BIN_WL_COPY,
            ids::BIN_WL_PASTE,
            ids::KEYBINDING,
            ids::WAYLAND_PROTOCOLS,
            ids::FCITX5_SERVICE,
            ids::ADDON_LOADER,
            ids::ADDON_LOADED,
            ids::ADDON_PROBE,
            ids::INJECT_FALLBACK,
        ] {
            assert!(
                checks.iter().all(|check| check.id != linux_only),
                "{linux_only} must not be a Windows platform check"
            );
        }
        assert!(checks.iter().all(|check| !check.is_fail()));
        assert!(checks.iter().all(|check| !check.hint.is_empty()));
    }
}
