//! Versioned Warp Scribe settings, their defaults, clamps and validation.
//!
//! `~/.warp/scribe/settings.json` is one flat snake_case JSON object with a
//! top-level `"schema_version": 1`. `osd` is named `show_popup`; `keep_audio`
//! and `key_file` are not settings (successful audio is never kept and the key
//! lives in its own private file). `start_at_login`, `close_to_tray`,
//! `reduce_motion` and `window_box` are app-level switches.
//!
//! Load/save ride the suite's versioned [`Store`]: unknown keys a newer build
//! wrote survive the next save, a newer `schema_version` is left untouched and
//! reported, and a malformed document is a readable error rather than a crash
//! at login. Writes are private (`0600`) and atomic. Defaults, ranges and
//! sanitising follow omarchy-scribe's `config.rs`/`settings.rs` (MIT; see
//! NOTICE).

use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use warpui_kit_platform::config::{Error as StoreError, Store};

use crate::paths::prepare_private_file;
pub use crate::shortcut::{DEFAULT_SHORTCUT, validate_shortcut};
use crate::whisper::config::WhisperDevice;
use crate::whisper::model::WhisperModel;

/// The only settings schema version this build reads or writes.
pub const SCHEMA_VERSION: u32 = 1;

/// The Scribe Realtime keyterm limits: 100 terms of at most 50 characters,
/// 1000 characters in total.
pub const MAX_KEYTERMS: usize = 100;
pub const MAX_KEYTERM_CHARS: usize = 50;
pub const MAX_KEYTERM_TOTAL_CHARS: usize = 1000;
/// `secondary_languages` narrows detection; more than a handful is a mistake.
pub const MAX_SECONDARY_LANGUAGES: usize = 10;
/// The server accepts 0.192-3.0 s for `vad_silence_threshold_secs`.
pub const MIN_VAD_SECS: f64 = 0.192;
pub const MAX_VAD_SECS: f64 = 3.0;
/// `commit_timeout_ms` is clamped to this range on load and refused outside it
/// on an edit.
pub const MIN_COMMIT_TIMEOUT_MS: u64 = 100;
pub const MAX_COMMIT_TIMEOUT_MS: u64 = 5_000;
/// The history retention defaults and limits.
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
pub const DEFAULT_RETENTION_ENTRIES: usize = 1_000;
pub const MIN_RETENTION_DAYS: u64 = 1;
pub const MAX_RETENTION_DAYS: u64 = 3_650;
pub const MAX_RETENTION_ENTRIES: usize = 100_000;
/// The default `max_session_secs`; 0 is not a positive limit.
pub const DEFAULT_MAX_SESSION_SECS: u64 = 600;
/// Default seconds after a finished overlay-mode take before the overlay
/// collapses to its microphone-only button.
pub const DEFAULT_OVERLAY_COLLAPSE_SECS: u64 = 8;
pub const MIN_OVERLAY_COLLAPSE_SECS: u64 = 2;
pub const MAX_OVERLAY_COLLAPSE_SECS: u64 = 120;
/// `keepalive_interval_ms`: 0 disables it, otherwise 500-10000 ms.
pub const MIN_KEEPALIVE_MS: u64 = 500;
pub const MAX_KEEPALIVE_MS: u64 = 10_000;
/// Local Whisper thread count: `auto` or 1..=16 (`MAX_MODEL_THREADS`).
pub const DEFAULT_WHISPER_THREADS: &str = "auto";
/// Local Whisper final-segment beam search: 1..=8.
pub const MIN_WHISPER_BEAM: u64 = 1;
pub const MAX_WHISPER_BEAM: u64 = 8;
pub const DEFAULT_WHISPER_BEAM: u64 = 5;
/// The suite's window floor and the largest side a remembered box may name.
pub const MIN_WINDOW_W: i32 = 640;
pub const MIN_WINDOW_H: i32 = 480;
pub const MAX_WINDOW_SIDE: i32 = 16_384;
pub const MAX_WINDOW_ORIGIN: i32 = 65_536;

/// How text reaches the focused app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectMode {
    #[default]
    Auto,
    Live,
    Deferred,
    /// Never type or paste: keep the whole transcript and copy it to the
    /// clipboard once at stop (used on Windows to avoid synthetic input).
    Clipboard,
    /// Copy the finished transcript and show it on the interactive overlay
    /// with Copy and New dictation actions; the overlay can collapse to a
    /// microphone button after a timeout.
    Overlay,
}

impl InjectMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Live => "live",
            Self::Deferred => "deferred",
            Self::Clipboard => "clipboard",
            Self::Overlay => "overlay",
        }
    }
}

impl InjectMode {
    /// Both explicit copy-only modes never touch the addon, focus tokens or
    /// Windows `SendInput`; the overlay mode adds the interactive surface.
    pub const fn is_copy_only(self) -> bool {
        matches!(self, Self::Clipboard | Self::Overlay)
    }
}

impl std::fmt::Display for InjectMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The clipboard policy of the paste path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardMode {
    #[default]
    Keep,
    Restore,
}

impl ClipboardMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Restore => "restore",
        }
    }
}

impl std::fmt::Display for ClipboardMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Which dictation engine runs the take. `elevenlabs` is the cloud Scribe
/// path (the default); `whisper` is the in-process local Whisper Medium model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    ElevenLabs,
    Whisper,
}

impl Engine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ElevenLabs => "elevenlabs",
            Self::Whisper => "whisper",
        }
    }
}

impl std::fmt::Display for Engine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// How a dictation take is transcribed. `live` streams audio to the recognizer
/// while speaking (the default); `batch` records the whole take and transcribes
/// it once with the batch endpoint after stop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DictationMode {
    #[default]
    Live,
    Batch,
}

impl DictationMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Batch => "batch",
        }
    }
}

impl std::fmt::Display for DictationMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// How the Scribe batch endpoint writes numbers. Only Scribe v3 honours this
/// field; the v2 fallback ignores it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchNumbersFormat {
    #[default]
    Digits,
    Words,
}

impl BatchNumbersFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Digits => "digits",
            Self::Words => "words",
        }
    }
}

impl std::fmt::Display for BatchNumbersFormat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A remembered main-window box in window pixels, the shape the suite's other
/// windows store (`{x, y, w, h}`). The rules match `warp-notes`: a side under
/// the 640x480 window floor is dropped, origins are clamped to a sane range
/// and an absurd side is clamped rather than reopened as a giant window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl WindowBox {
    pub fn sane(self) -> Option<Self> {
        if self.w < MIN_WINDOW_W || self.h < MIN_WINDOW_H {
            return None;
        }
        Some(Self {
            x: self.x.clamp(-MAX_WINDOW_ORIGIN, MAX_WINDOW_ORIGIN),
            y: self.y.clamp(-MAX_WINDOW_ORIGIN, MAX_WINDOW_ORIGIN),
            w: self.w.min(MAX_WINDOW_SIDE),
            h: self.h.min(MAX_WINDOW_SIDE),
        })
    }
}

/// The settings document written into `~/.warp/scribe/settings.json`.
///
/// No API key ever lives here; the key has its own private store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The dictation engine: ElevenLabs Scribe (default) or the local Whisper
    /// Medium model.
    pub engine: Engine,
    /// When the engine is ElevenLabs, a failed take's retry may use the
    /// verified local model instead of the cloud batch endpoint (default off).
    pub fallback_to_local: bool,
    /// Live streaming dictation (default) or record-then-batch dictation.
    pub dictation_mode: DictationMode,
    /// Scribe batch: omit filler words, repetitions and false starts
    /// (`no_verbatim`). On by default because the batch benefits are on.
    pub batch_no_verbatim: bool,
    /// Scribe batch: write numbers as digits (default) or words.
    pub batch_numbers_format: BatchNumbersFormat,
    /// Scribe batch: tag non-speech audio events in the transcript
    /// (`tag_audio_events`). Off by default so transcripts stay clean.
    pub batch_tag_audio_events: bool,
    pub model: String,
    pub language: String,
    /// The local Whisper engine's language (`auto` or a 2-3 letter code).
    /// Kept separate from the ElevenLabs `language` so switching engines
    /// never rewrites the other engine's language.
    pub whisper_language: String,
    /// The local Whisper model file to use (default `medium_q8_0`).
    pub whisper_model: WhisperModel,
    /// Worker thread count for local inference: `auto` (all logical CPUs,
    /// capped at 16) or an explicit 1..=16.
    pub whisper_threads: String,
    /// Beam search width for local final segments (1..=8, default 5).
    pub whisper_beam: u64,
    /// Shrink the encoder window to the audio length on takes under 30 s.
    pub whisper_adaptive_audio_ctx: bool,
    /// Local compute device (`cpu` default or `vulkan` when built in).
    pub whisper_device: WhisperDevice,
    pub commit: String,
    pub vad_silence_threshold_secs: f64,
    pub keyterms: Vec<String>,
    pub filter_background_audio: bool,
    pub multilang_mode: bool,
    pub secondary_languages: Vec<String>,
    pub keepalive_interval_ms: u64,
    pub reconnect_context: bool,
    pub inject: InjectMode,
    pub live_preedit: bool,
    pub hold_live: bool,
    pub commit_timeout_ms: u64,
    pub clipboard: ClipboardMode,
    pub paste_settle_ms: u64,
    /// The old `osd` setting, renamed: show the live overlay/popup.
    pub show_popup: bool,
    /// Seconds a finished overlay-mode card stays expanded before it collapses
    /// to the microphone button (default 8).
    pub overlay_collapse_secs: u64,
    pub tones: bool,
    pub pause_media: bool,
    pub max_session_secs: u64,
    pub history: bool,
    pub history_retention_days: u64,
    pub history_retention_entries: usize,
    /// Start the tray app at login (default true).
    pub start_at_login: bool,
    /// Closing the main window leaves the app in the tray (default true).
    pub close_to_tray: bool,
    /// Shared family motion switch: no animated overlay voice display.
    pub reduce_motion: bool,
    /// The selectable dictation shortcut (default `right-alt`).
    pub shortcut: String,
    /// The main window's last box, restored on the next launch.
    pub window_box: Option<WindowBox>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            engine: Engine::ElevenLabs,
            fallback_to_local: false,
            dictation_mode: DictationMode::Live,
            batch_no_verbatim: true,
            batch_numbers_format: BatchNumbersFormat::Digits,
            batch_tag_audio_events: false,
            model: "scribe_v3_live".to_string(),
            language: "auto".to_string(),
            whisper_language: "auto".to_string(),
            whisper_model: WhisperModel::MediumQ8_0,
            whisper_threads: DEFAULT_WHISPER_THREADS.to_string(),
            whisper_beam: DEFAULT_WHISPER_BEAM,
            whisper_adaptive_audio_ctx: false,
            whisper_device: WhisperDevice::Cpu,
            commit: "turn_prediction".to_string(),
            vad_silence_threshold_secs: 2.5,
            keyterms: Vec::new(),
            filter_background_audio: false,
            multilang_mode: false,
            secondary_languages: Vec::new(),
            keepalive_interval_ms: 0,
            reconnect_context: true,
            inject: InjectMode::Auto,
            live_preedit: true,
            hold_live: true,
            commit_timeout_ms: 500,
            clipboard: ClipboardMode::Keep,
            paste_settle_ms: 250,
            show_popup: true,
            overlay_collapse_secs: DEFAULT_OVERLAY_COLLAPSE_SECS,
            tones: true,
            pause_media: true,
            max_session_secs: DEFAULT_MAX_SESSION_SECS,
            history: true,
            history_retention_days: DEFAULT_RETENTION_DAYS,
            history_retention_entries: DEFAULT_RETENTION_ENTRIES,
            start_at_login: true,
            close_to_tray: true,
            reduce_motion: false,
            shortcut: DEFAULT_SHORTCUT.to_string(),
            window_box: None,
        }
    }
}

/// The keys the panel and CLI edit, as strings on the wire. This is the old
/// 14-field panel set with `osd` renamed `show_popup`.
pub const PANEL_FIELDS: [&str; 14] = [
    "model",
    "language",
    "commit",
    "vad_silence_threshold_secs",
    "keyterms",
    "filter_background_audio",
    "multilang_mode",
    "secondary_languages",
    "keepalive_interval_ms",
    "reconnect_context",
    "inject",
    "show_popup",
    "tones",
    "pause_media",
];

/// Every app setting and switch, accepted by
/// [`apply_changes`]. `keep_audio`, `key_file` and the old `osd` name are not
/// settings in Warp Scribe.
pub const FIELDS: [&str; 40] = [
    "engine",
    "fallback_to_local",
    "dictation_mode",
    "batch_no_verbatim",
    "batch_numbers_format",
    "batch_tag_audio_events",
    "model",
    "language",
    "whisper_language",
    "whisper_model",
    "whisper_threads",
    "whisper_beam",
    "whisper_adaptive_audio_ctx",
    "whisper_device",
    "commit",
    "vad_silence_threshold_secs",
    "keyterms",
    "filter_background_audio",
    "multilang_mode",
    "secondary_languages",
    "keepalive_interval_ms",
    "reconnect_context",
    "inject",
    "live_preedit",
    "hold_live",
    "commit_timeout_ms",
    "clipboard",
    "paste_settle_ms",
    "show_popup",
    "overlay_collapse_secs",
    "tones",
    "pause_media",
    "max_session_secs",
    "history",
    "history_retention_days",
    "history_retention_entries",
    "start_at_login",
    "close_to_tray",
    "reduce_motion",
    "shortcut",
];

/// One value as the CLI and the panel send it: always a string, parsed by key.
pub type Changes = BTreeMap<String, String>;

/// The settings document plus where it came from and whether a key is present.
/// The key itself is never part of this document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsSnapshot {
    pub path: String,
    #[serde(flatten)]
    pub settings: Settings,
    pub key_present: bool,
}

impl SettingsSnapshot {
    pub fn new(settings: &Settings, path: &Path, key_present: bool) -> Self {
        Self {
            path: path.display().to_string(),
            settings: settings.clone(),
            key_present,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SettingsError {
    #[error("{path}: {message}")]
    Read { path: String, message: String },
    #[error("cannot write {path}: {message}")]
    Write { path: String, message: String },
    #[error("{0}")]
    Invalid(String),
    #[error(
        "{path}: schema_version {found} is newer than this build's {supported}; leaving it untouched"
    )]
    Newer {
        path: String,
        found: u64,
        supported: u32,
    },
}

impl Settings {
    /// The model identifier recorded in status/history for the active engine:
    /// the configured Scribe model, or the single pinned local model.
    pub fn display_model(&self) -> String {
        match self.engine {
            Engine::ElevenLabs => match self.dictation_mode {
                DictationMode::Live => self.model.clone(),
                DictationMode::Batch => crate::provider::BATCH_MODEL.to_string(),
            },
            Engine::Whisper => self.whisper_model.model_id().to_string(),
        }
    }

    /// The language setting that applies to the currently selected engine.
    pub fn active_language(&self) -> &str {
        match self.engine {
            Engine::ElevenLabs => &self.language,
            Engine::Whisper => &self.whisper_language,
        }
    }

    /// Load the settings document.
    ///
    /// A missing file is valid and yields defaults. A newer schema, malformed
    /// JSON or an unexpected shape is a readable [`SettingsError`]; callers
    /// that must start anyway use [`Settings::load_or_default`]. Values that
    /// the old app clamped or sanitised on load are sanitised here with
    /// warnings (which never contain a key).
    pub fn load(path: &Path) -> Result<(Self, Vec<String>), SettingsError> {
        let store = Store::<Settings>::new(path).preserving_unknown();
        let settings = match store.load() {
            Ok(settings) => settings,
            Err(StoreError::Newer { found, supported }) => {
                return Err(SettingsError::Newer {
                    path: path.display().to_string(),
                    found,
                    supported,
                });
            }
            Err(error) => {
                let message = match &error {
                    StoreError::Json(_) | StoreError::NotAnObject | StoreError::Unversioned => {
                        format!("invalid settings: {error}")
                    }
                    StoreError::Older { .. } => {
                        format!("unsupported older settings schema: {error}")
                    }
                    StoreError::Io(_) | StoreError::Newer { .. } => error.to_string(),
                };
                return Err(SettingsError::Read {
                    path: path.display().to_string(),
                    message,
                });
            }
        };
        let mut warnings = Vec::new();
        warn_if_readable(path, &mut warnings);
        let (settings, sanitize_warnings) = settings.sanitized(path);
        warnings.extend(sanitize_warnings);
        Ok((settings, warnings))
    }

    /// Load the settings without ever failing: a missing, malformed or newer
    /// file yields defaults plus a readable error sentence. The file is left
    /// exactly as it was.
    pub fn load_or_default(path: &Path) -> (Self, Vec<String>, Option<String>) {
        match Self::load(path) {
            Ok((settings, warnings)) => (settings, warnings, None),
            Err(error) => (Self::default(), Vec::new(), Some(error.to_string())),
        }
    }

    /// Save the settings document atomically and privately (`0600`, parent
    /// `0700`), preserving keys this build does not know and refusing to
    /// replace a newer `schema_version`.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        // Check for a newer schema before touching permissions or creating a
        // placeholder, so "left untouched" means the file itself is untouched.
        if let Err(StoreError::Newer { found, supported }) = Store::<Settings>::new(path).load() {
            return Err(SettingsError::Newer {
                path: path.display().to_string(),
                found,
                supported,
            });
        }
        prepare_private_file(path).map_err(|error| SettingsError::Write {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
        let store = Store::<Settings>::new(path).preserving_unknown();
        match store.save(self) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                }
                // The suite store may write a replacement via its own temp
                // file and rename; tighten the final file's Windows DACL even
                // if that replacement only inherited the private parent's ACE.
                #[cfg(windows)]
                crate::paths::tighten_private_file(path).map_err(|error| SettingsError::Write {
                    path: path.display().to_string(),
                    message: error.to_string(),
                })?;
                Ok(())
            }
            Err(StoreError::Newer { found, supported }) => Err(SettingsError::Newer {
                path: path.display().to_string(),
                found,
                supported,
            }),
            Err(error) => Err(SettingsError::Write {
                path: path.display().to_string(),
                message: error.to_string(),
            }),
        }
    }

    /// Clamp and sanitise the values a hand-edited file may hold. Warnings
    /// name what changed and the file they came from; they never include a
    /// key. The transforms match the old `config.rs` load path.
    pub fn sanitized(mut self, path: &Path) -> (Self, Vec<String>) {
        let label = path.display().to_string();
        let mut warnings = Vec::new();

        if !matches!(self.commit.as_str(), "vad" | "manual" | "turn_prediction") {
            warnings.push(format!(
                "{label}: commit `{}` is not vad, manual or turn_prediction; using `vad`",
                self.commit
            ));
            self.commit = "vad".to_string();
        }

        self.keyterms = sanitize_keyterms(&label, &self.keyterms, &mut warnings);
        self.secondary_languages =
            sanitize_languages(&label, &self.secondary_languages, &mut warnings);
        self.keepalive_interval_ms =
            sanitize_keepalive(&label, self.keepalive_interval_ms, &mut warnings);

        match validate_whisper_threads(&self.whisper_threads) {
            Ok(canonical) => self.whisper_threads = canonical,
            Err(error) => {
                warnings.push(format!(
                    "{label}: {error}; using `{DEFAULT_WHISPER_THREADS}`"
                ));
                self.whisper_threads = DEFAULT_WHISPER_THREADS.to_string();
            }
        }
        if !(MIN_WHISPER_BEAM..=MAX_WHISPER_BEAM).contains(&self.whisper_beam) {
            warnings.push(format!(
                "{label}: whisper_beam {} is outside {MIN_WHISPER_BEAM}..={MAX_WHISPER_BEAM}; using {DEFAULT_WHISPER_BEAM}",
                self.whisper_beam
            ));
            self.whisper_beam = DEFAULT_WHISPER_BEAM;
        }

        match validate_shortcut(&self.shortcut) {
            Ok(canonical) => self.shortcut = canonical,
            Err(error) => {
                warnings.push(format!("{label}: {error}; using `{DEFAULT_SHORTCUT}`"));
                self.shortcut = DEFAULT_SHORTCUT.to_string();
            }
        }

        if !self.vad_silence_threshold_secs.is_finite() {
            warnings.push(format!(
                "{label}: vad_silence_threshold_secs must be a finite number; using 2.5"
            ));
            self.vad_silence_threshold_secs = 2.5;
        } else if self.vad_silence_threshold_secs < MIN_VAD_SECS {
            warnings.push(format!(
                "{label}: vad_silence_threshold_secs {} is below {MIN_VAD_SECS} s; using {MIN_VAD_SECS}",
                self.vad_silence_threshold_secs
            ));
            self.vad_silence_threshold_secs = MIN_VAD_SECS;
        } else if self.vad_silence_threshold_secs > MAX_VAD_SECS {
            warnings.push(format!(
                "{label}: vad_silence_threshold_secs {} is above {MAX_VAD_SECS} s; using {MAX_VAD_SECS}",
                self.vad_silence_threshold_secs
            ));
            self.vad_silence_threshold_secs = MAX_VAD_SECS;
        }

        if self.commit_timeout_ms < MIN_COMMIT_TIMEOUT_MS {
            warnings.push(format!(
                "{label}: commit_timeout_ms {} is below {MIN_COMMIT_TIMEOUT_MS} ms; using {MIN_COMMIT_TIMEOUT_MS}",
                self.commit_timeout_ms
            ));
            self.commit_timeout_ms = MIN_COMMIT_TIMEOUT_MS;
        } else if self.commit_timeout_ms > MAX_COMMIT_TIMEOUT_MS {
            warnings.push(format!(
                "{label}: commit_timeout_ms {} is above {MAX_COMMIT_TIMEOUT_MS} ms; using {MAX_COMMIT_TIMEOUT_MS}",
                self.commit_timeout_ms
            ));
            self.commit_timeout_ms = MAX_COMMIT_TIMEOUT_MS;
        }

        if self.history_retention_days < MIN_RETENTION_DAYS
            || self.history_retention_days > MAX_RETENTION_DAYS
        {
            warnings.push(format!(
                "{label}: history_retention_days {} is outside 1..=3650; using {DEFAULT_RETENTION_DAYS}",
                self.history_retention_days
            ));
            self.history_retention_days = DEFAULT_RETENTION_DAYS;
        }

        if self.history_retention_entries == 0
            || self.history_retention_entries > MAX_RETENTION_ENTRIES
        {
            warnings.push(format!(
                "{label}: history_retention_entries {} is outside 1..=100000; using {DEFAULT_RETENTION_ENTRIES}",
                self.history_retention_entries
            ));
            self.history_retention_entries = DEFAULT_RETENTION_ENTRIES;
        }

        if self.max_session_secs == 0 {
            warnings.push(format!(
                "{label}: max_session_secs must be positive; using {DEFAULT_MAX_SESSION_SECS}"
            ));
            self.max_session_secs = DEFAULT_MAX_SESSION_SECS;
        }

        if self.overlay_collapse_secs < MIN_OVERLAY_COLLAPSE_SECS {
            warnings.push(format!(
                "{label}: overlay_collapse_secs {} is below {MIN_OVERLAY_COLLAPSE_SECS} s; using {MIN_OVERLAY_COLLAPSE_SECS}",
                self.overlay_collapse_secs
            ));
            self.overlay_collapse_secs = MIN_OVERLAY_COLLAPSE_SECS;
        } else if self.overlay_collapse_secs > MAX_OVERLAY_COLLAPSE_SECS {
            warnings.push(format!(
                "{label}: overlay_collapse_secs {} is above {MAX_OVERLAY_COLLAPSE_SECS} s; using {MAX_OVERLAY_COLLAPSE_SECS}",
                self.overlay_collapse_secs
            ));
            self.overlay_collapse_secs = MAX_OVERLAY_COLLAPSE_SECS;
        }

        if let Some(stored) = self.window_box {
            match stored.sane() {
                Some(sane) if sane == stored => {}
                Some(sane) => {
                    warnings.push(format!(
                        "{label}: window_box {stored:?} is outside the window bounds; using {sane:?}"
                    ));
                    self.window_box = Some(sane);
                }
                None => {
                    warnings.push(format!(
                        "{label}: window_box {stored:?} is below the {MIN_WINDOW_W}x{MIN_WINDOW_H} floor; dropping it"
                    ));
                    self.window_box = None;
                }
            }
        }

        (self, warnings)
    }
}

fn warn_if_readable(path: &Path, warnings: &mut Vec<String>) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(path) {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                warnings.push(format!(
                    "{}: mode {:o} is readable by group/other; use 0600",
                    path.display(),
                    mode & 0o777
                ));
            }
        }
    }
    #[cfg(windows)]
    if path.exists() && !crate::windows_support::has_owner_only_acl(path, false) {
        warnings.push(format!(
            "{}: the ACL is not owner-only; re-save the settings in Warp Scribe",
            path.display()
        ));
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (path, warnings);
}

fn sanitize_keyterms(label: &str, raw: &[String], warnings: &mut Vec<String>) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut total = 0usize;
    let mut dropped_long = 0usize;
    let mut dropped_extra = 0usize;

    for term in raw {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        if term.chars().count() > MAX_KEYTERM_CHARS {
            dropped_long += 1;
            continue;
        }
        let chars = term.chars().count();
        let separator = usize::from(!terms.is_empty());
        if terms.len() == MAX_KEYTERMS || total + separator + chars > MAX_KEYTERM_TOTAL_CHARS {
            dropped_extra += 1;
            continue;
        }
        if terms.iter().any(|existing| existing == term) {
            continue;
        }
        total += separator + chars;
        terms.push(term.to_string());
    }

    if dropped_long > 0 {
        warnings.push(format!(
            "{label}: {dropped_long} keyterm(s) are longer than {MAX_KEYTERM_CHARS} characters and were dropped"
        ));
    }
    if dropped_extra > 0 {
        warnings.push(format!(
            "{label}: {dropped_extra} keyterm(s) exceed the {MAX_KEYTERMS}-term/{MAX_KEYTERM_TOTAL_CHARS}-character realtime limit and were dropped"
        ));
    }
    terms
}

fn sanitize_languages(label: &str, raw: &[String], warnings: &mut Vec<String>) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    for language in raw {
        let language = language.trim().to_ascii_lowercase();
        if language.is_empty() {
            continue;
        }
        let valid = (2..=3).contains(&language.len())
            && language.chars().all(|ch| ch.is_ascii_alphabetic());
        if !valid {
            warnings.push(format!(
                "{label}: secondary language `{language}` is not a 2-3 letter code and was dropped"
            ));
            continue;
        }
        if languages.len() == MAX_SECONDARY_LANGUAGES {
            warnings.push(format!(
                "{label}: more than {MAX_SECONDARY_LANGUAGES} secondary languages; the rest were dropped"
            ));
            break;
        }
        if !languages.iter().any(|existing| existing == &language) {
            languages.push(language);
        }
    }
    languages
}

fn sanitize_keepalive(label: &str, raw: u64, warnings: &mut Vec<String>) -> u64 {
    if raw == 0 || (MIN_KEEPALIVE_MS..=MAX_KEEPALIVE_MS).contains(&raw) {
        return raw;
    }
    warnings.push(format!(
        "{label}: keepalive_interval_ms {raw} is outside {MIN_KEEPALIVE_MS}-{MAX_KEEPALIVE_MS} ms; using 0 (off)"
    ));
    0
}

// ---------------------------------------------------------------------------
// Validation and the atomic, unknown-preserving edit path
// ---------------------------------------------------------------------------

fn parse_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, SettingsError> {
    match raw.to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(SettingsError::Invalid(format!(
            "{key} must be `true` or `false`, not `{other}`"
        ))),
    }
}

/// Validate a model id: 1-64 characters of letters, digits, `.`, `_` or `-`.
pub fn validate_model(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let valid = !raw.is_empty()
        && raw.len() <= 64
        && raw
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    if valid {
        Ok(raw.to_string())
    } else {
        Err(format!(
            "model must be 1-64 characters of letters, digits, `.`, `_` or `-`, not `{raw}`"
        ))
    }
}

/// Validate `language`: `auto` (normalised) or a 2-3 letter code.
pub fn validate_language(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let auto = raw.eq_ignore_ascii_case("auto");
    let code = (2..=3).contains(&raw.len()) && raw.chars().all(|ch| ch.is_ascii_alphabetic());
    if !auto && !code {
        return Err(format!(
            "language must be `auto` or a 2-3 letter code such as `tr`, not `{raw}`"
        ));
    }
    Ok(if auto {
        "auto".to_string()
    } else {
        raw.to_string()
    })
}

/// Validate the dictation engine name (`elevenlabs` or `whisper`).
pub fn validate_engine(raw: &str) -> Result<String, String> {
    match raw.trim() {
        "elevenlabs" | "whisper" => Ok(raw.trim().to_string()),
        other => Err(format!(
            "engine must be `elevenlabs` or `whisper`, not `{other}`"
        )),
    }
}

/// Validate the dictation mode name (`live` or `batch`).
pub fn validate_dictation_mode(raw: &str) -> Result<String, String> {
    match raw.trim() {
        "live" | "batch" => Ok(raw.trim().to_string()),
        other => Err(format!(
            "dictation_mode must be `live` or `batch`, not `{other}`"
        )),
    }
}

/// Validate `whisper_threads`: `auto` or an integer 1..=16.
pub fn validate_whisper_threads(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("auto") {
        return Ok(DEFAULT_WHISPER_THREADS.to_string());
    }
    let Ok(threads) = raw.parse::<usize>() else {
        return Err(format!(
            "whisper_threads must be `auto` or a whole number from 1 to {}, not `{raw}`",
            crate::whisper::MAX_MODEL_THREADS
        ));
    };
    if (1..=crate::whisper::MAX_MODEL_THREADS).contains(&threads) {
        Ok(threads.to_string())
    } else {
        Err(format!(
            "whisper_threads must be `auto` or from 1 to {}, not `{raw}`",
            crate::whisper::MAX_MODEL_THREADS
        ))
    }
}

/// Parse `whisper_threads` into `None` (auto) or an explicit worker count.
pub fn parse_whisper_threads(raw: &str) -> Result<Option<usize>, String> {
    let canonical = validate_whisper_threads(raw)?;
    Ok(if canonical == DEFAULT_WHISPER_THREADS {
        None
    } else {
        Some(canonical.parse::<usize>().unwrap_or(1))
    })
}

/// Validate `whisper_beam`: 1..=8.
pub fn validate_whisper_beam(value: u64) -> Result<u64, String> {
    if (MIN_WHISPER_BEAM..=MAX_WHISPER_BEAM).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "whisper_beam must be between {MIN_WHISPER_BEAM} and {MAX_WHISPER_BEAM}"
        ))
    }
}

/// Validate a local Whisper model value, returning its canonical name.
pub fn validate_whisper_model(raw: &str) -> Result<String, String> {
    WhisperModel::parse(raw)
        .map(|model| model.as_str().to_string())
        .ok_or_else(|| {
            let values: Vec<&str> = WhisperModel::ALL
                .iter()
                .map(|model| model.as_str())
                .collect();
            format!(
                "whisper_model must be one of {}, not `{raw}`",
                values.join(", ")
            )
        })
}

/// Validate a local Whisper device value (`cpu` or `vulkan`).
pub fn validate_whisper_device(raw: &str) -> Result<String, String> {
    WhisperDevice::parse(raw)
        .map(|device| device.as_str().to_string())
        .ok_or_else(|| format!("whisper_device must be `cpu` or `vulkan`, not `{raw}`"))
}

/// Validate the Scribe batch numbers format (`digits` or `words`).
pub fn validate_batch_numbers_format(raw: &str) -> Result<String, String> {
    match raw.trim() {
        "digits" | "words" => Ok(raw.trim().to_string()),
        other => Err(format!(
            "batch_numbers_format must be `digits` or `words`, not `{other}`"
        )),
    }
}

/// Validate the commit strategy name.
pub fn validate_commit(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    match raw {
        "vad" | "manual" | "turn_prediction" => Ok(raw.to_string()),
        other => Err(format!(
            "commit must be `vad`, `manual` or `turn_prediction`, not `{other}`"
        )),
    }
}

pub fn validate_vad(value: f64) -> Result<f64, String> {
    if value.is_finite() && (MIN_VAD_SECS..=MAX_VAD_SECS).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "vad_silence_threshold_secs must be between {MIN_VAD_SECS} and {MAX_VAD_SECS} seconds"
        ))
    }
}

/// Validate a typed keyterm list against the realtime limits, returning the
/// trimmed list. Empty terms are ignored; duplicates are kept (as the old
/// panel did) so the caller sees exactly what it sent.
pub fn validate_keyterms(terms: &[String]) -> Result<Vec<String>, String> {
    let mut cleaned: Vec<String> = Vec::new();
    for term in terms {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        let chars = term.chars().count();
        if chars > MAX_KEYTERM_CHARS {
            return Err(format!(
                "the keyterm `{term}` is longer than {MAX_KEYTERM_CHARS} characters"
            ));
        }
        cleaned.push(term.to_string());
    }
    if cleaned.len() > MAX_KEYTERMS {
        return Err(format!(
            "keyterms must hold at most {MAX_KEYTERMS} terms, not {}",
            cleaned.len()
        ));
    }
    let total: usize = cleaned.iter().map(|term| term.chars().count() + 1).sum();
    if total > MAX_KEYTERM_TOTAL_CHARS {
        return Err(format!(
            "keyterms must hold at most {MAX_KEYTERM_TOTAL_CHARS} characters in total"
        ));
    }
    Ok(cleaned)
}

/// Validate a typed secondary-language list: 2-3 letter codes, lowercased,
/// unique, at most 10.
pub fn validate_secondary_languages(terms: &[String]) -> Result<Vec<String>, String> {
    let mut languages: Vec<String> = Vec::new();
    for language in terms {
        let language = language.trim().to_ascii_lowercase();
        if language.is_empty() {
            continue;
        }
        let valid = (2..=3).contains(&language.len())
            && language.chars().all(|ch| ch.is_ascii_alphabetic());
        if !valid {
            return Err(format!(
                "secondary_languages must be 2-3 letter codes separated by commas, not `{language}`"
            ));
        }
        if languages.len() == MAX_SECONDARY_LANGUAGES {
            return Err(format!(
                "secondary_languages accepts at most {MAX_SECONDARY_LANGUAGES} codes"
            ));
        }
        if !languages.contains(&language) {
            languages.push(language);
        }
    }
    Ok(languages)
}

pub fn validate_keepalive(value: u64) -> Result<u64, String> {
    if value == 0 || (MIN_KEEPALIVE_MS..=MAX_KEEPALIVE_MS).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "keepalive_interval_ms must be 0 (off) or {MIN_KEEPALIVE_MS}-{MAX_KEEPALIVE_MS} ms"
        ))
    }
}

pub fn validate_commit_timeout(value: u64) -> Result<u64, String> {
    if (MIN_COMMIT_TIMEOUT_MS..=MAX_COMMIT_TIMEOUT_MS).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "commit_timeout_ms must be between {MIN_COMMIT_TIMEOUT_MS} and {MAX_COMMIT_TIMEOUT_MS} ms"
        ))
    }
}

pub fn validate_retention_days(value: u64) -> Result<u64, String> {
    if (MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "history_retention_days must be between {MIN_RETENTION_DAYS} and {MAX_RETENTION_DAYS}"
        ))
    }
}

pub fn validate_retention_entries(value: usize) -> Result<usize, String> {
    if (1..=MAX_RETENTION_ENTRIES).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "history_retention_entries must be between 1 and {MAX_RETENTION_ENTRIES}"
        ))
    }
}

pub fn validate_max_session_secs(value: u64) -> Result<u64, String> {
    if value == 0 {
        Err("max_session_secs must be a positive integer".to_string())
    } else {
        Ok(value)
    }
}

pub fn validate_overlay_collapse_secs(value: u64) -> Result<u64, String> {
    if (MIN_OVERLAY_COLLAPSE_SECS..=MAX_OVERLAY_COLLAPSE_SECS).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "overlay_collapse_secs must be between {MIN_OVERLAY_COLLAPSE_SECS} and {MAX_OVERLAY_COLLAPSE_SECS} seconds"
        ))
    }
}

/// Parse an injection mode name (`auto`, `live`, `deferred`, `clipboard` or
/// `overlay`).
pub fn parse_inject_mode(raw: &str) -> Result<InjectMode, String> {
    match raw.trim() {
        "auto" => Ok(InjectMode::Auto),
        "live" => Ok(InjectMode::Live),
        "deferred" => Ok(InjectMode::Deferred),
        "clipboard" => Ok(InjectMode::Clipboard),
        "overlay" => Ok(InjectMode::Overlay),
        other => Err(format!(
            "inject must be auto, live, deferred, clipboard or overlay, not `{other}`"
        )),
    }
}

/// Parse a clipboard policy name (`keep` or `restore`).
pub fn parse_clipboard_mode(raw: &str) -> Result<ClipboardMode, String> {
    match raw.trim() {
        "keep" => Ok(ClipboardMode::Keep),
        "restore" => Ok(ClipboardMode::Restore),
        other => Err(format!("clipboard must be keep or restore, not `{other}`")),
    }
}

fn parse_engine(raw: &str) -> Result<Engine, SettingsError> {
    match raw.trim() {
        "elevenlabs" => Ok(Engine::ElevenLabs),
        "whisper" => Ok(Engine::Whisper),
        other => Err(invalid(format!(
            "engine must be `elevenlabs` or `whisper`, not `{other}`"
        ))),
    }
}

fn parse_dictation_mode(raw: &str) -> Result<DictationMode, SettingsError> {
    match raw.trim() {
        "live" => Ok(DictationMode::Live),
        "batch" => Ok(DictationMode::Batch),
        other => Err(invalid(format!(
            "dictation_mode must be `live` or `batch`, not `{other}`"
        ))),
    }
}

fn parse_batch_numbers_format(raw: &str) -> Result<BatchNumbersFormat, SettingsError> {
    match raw.trim() {
        "digits" => Ok(BatchNumbersFormat::Digits),
        "words" => Ok(BatchNumbersFormat::Words),
        other => Err(invalid(format!(
            "batch_numbers_format must be `digits` or `words`, not `{other}`"
        ))),
    }
}

fn parse_inject(raw: &str) -> Result<InjectMode, SettingsError> {
    parse_inject_mode(raw).map_err(invalid)
}

fn parse_clipboard(raw: &str) -> Result<ClipboardMode, SettingsError> {
    parse_clipboard_mode(raw).map_err(invalid)
}

fn invalid(message: impl Into<String>) -> SettingsError {
    SettingsError::Invalid(message.into())
}

fn parse_u64(key: &str, raw: &str) -> Result<u64, SettingsError> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| invalid(format!("{key} must be a whole number, not `{raw}`")))
}

/// Apply one validated `key = raw` edit to `settings`. Nothing is written
/// here; any error leaves the in-memory document untouched by the caller.
fn apply_change(settings: &mut Settings, key: &str, raw: &str) -> Result<(), SettingsError> {
    let raw = raw.trim();
    match key {
        "engine" => settings.engine = parse_engine(raw)?,
        "fallback_to_local" => settings.fallback_to_local = parse_bool(key, raw)?,
        "dictation_mode" => settings.dictation_mode = parse_dictation_mode(raw)?,
        "batch_no_verbatim" => settings.batch_no_verbatim = parse_bool(key, raw)?,
        "batch_numbers_format" => {
            settings.batch_numbers_format = parse_batch_numbers_format(raw)?;
        }
        "batch_tag_audio_events" => settings.batch_tag_audio_events = parse_bool(key, raw)?,
        "model" => settings.model = validate_model(raw).map_err(invalid)?,
        "language" => settings.language = validate_language(raw).map_err(invalid)?,
        "whisper_language" => {
            settings.whisper_language = validate_language(raw).map_err(invalid)?
        }
        "whisper_model" => {
            let canonical = validate_whisper_model(raw).map_err(invalid)?;
            settings.whisper_model = WhisperModel::parse(&canonical)
                .expect("validate_whisper_model returns a known model");
        }
        "whisper_threads" => {
            settings.whisper_threads = validate_whisper_threads(raw).map_err(invalid)?;
        }
        "whisper_beam" => {
            let value = parse_u64(key, raw)?;
            settings.whisper_beam = validate_whisper_beam(value).map_err(invalid)?;
        }
        "whisper_adaptive_audio_ctx" => {
            settings.whisper_adaptive_audio_ctx = parse_bool(key, raw)?;
        }
        "whisper_device" => {
            let canonical = validate_whisper_device(raw).map_err(invalid)?;
            settings.whisper_device = WhisperDevice::parse(&canonical)
                .expect("validate_whisper_device returns a known device");
        }
        "commit" => settings.commit = validate_commit(raw).map_err(invalid)?,
        "vad_silence_threshold_secs" => {
            let number: f64 = raw.parse().map_err(|_| {
                invalid(format!(
                    "vad_silence_threshold_secs must be a number, not `{raw}`"
                ))
            })?;
            settings.vad_silence_threshold_secs = validate_vad(number).map_err(invalid)?;
        }
        "keyterms" => {
            let terms = parse_list(raw);
            settings.keyterms = validate_keyterms(&terms).map_err(invalid)?;
        }
        "secondary_languages" => {
            let terms = parse_list(raw);
            settings.secondary_languages = validate_secondary_languages(&terms).map_err(invalid)?;
        }
        "keepalive_interval_ms" => {
            let value = parse_u64(key, raw)?;
            settings.keepalive_interval_ms = validate_keepalive(value).map_err(invalid)?;
        }
        "commit_timeout_ms" => {
            let value = parse_u64(key, raw)?;
            settings.commit_timeout_ms = validate_commit_timeout(value).map_err(invalid)?;
        }
        "paste_settle_ms" => {
            settings.paste_settle_ms = parse_u64(key, raw)?;
        }
        "overlay_collapse_secs" => {
            let value = parse_u64(key, raw)?;
            settings.overlay_collapse_secs =
                validate_overlay_collapse_secs(value).map_err(invalid)?;
        }
        "max_session_secs" => {
            let value = parse_u64(key, raw)?;
            settings.max_session_secs = validate_max_session_secs(value).map_err(invalid)?;
        }
        "history_retention_days" => {
            let value = parse_u64(key, raw)?;
            settings.history_retention_days = validate_retention_days(value).map_err(invalid)?;
        }
        "history_retention_entries" => {
            let value = parse_u64(key, raw)?;
            let value = usize::try_from(value)
                .map_err(|_| invalid("history_retention_entries is outside the supported range"))?;
            settings.history_retention_entries =
                validate_retention_entries(value).map_err(invalid)?;
        }
        "inject" => settings.inject = parse_inject(raw)?,
        "clipboard" => settings.clipboard = parse_clipboard(raw)?,
        "filter_background_audio" => settings.filter_background_audio = parse_bool(key, raw)?,
        "multilang_mode" => settings.multilang_mode = parse_bool(key, raw)?,
        "reconnect_context" => settings.reconnect_context = parse_bool(key, raw)?,
        "live_preedit" => settings.live_preedit = parse_bool(key, raw)?,
        "hold_live" => settings.hold_live = parse_bool(key, raw)?,
        "show_popup" => settings.show_popup = parse_bool(key, raw)?,
        "tones" => settings.tones = parse_bool(key, raw)?,
        "pause_media" => settings.pause_media = parse_bool(key, raw)?,
        "history" => settings.history = parse_bool(key, raw)?,
        "start_at_login" => settings.start_at_login = parse_bool(key, raw)?,
        "close_to_tray" => settings.close_to_tray = parse_bool(key, raw)?,
        "reduce_motion" => settings.reduce_motion = parse_bool(key, raw)?,
        "shortcut" => settings.shortcut = validate_shortcut(raw).map_err(invalid)?,
        other => {
            return Err(invalid(format!(
                "unknown setting `{other}`; the panel edits {}",
                FIELDS.join(", ")
            )));
        }
    }
    Ok(())
}

/// Apply `changes` to the settings at `path` atomically.
///
/// The current document is loaded (missing means defaults), every key is
/// validated, the whole document is saved (unknown keys survive), and only
/// then is the file replaced. Any validation, read or write error leaves the
/// file byte-identical. A rejected edit does not change the running settings.
pub fn apply_changes(path: &Path, changes: &Changes) -> Result<Settings, SettingsError> {
    if changes.is_empty() {
        return Err(invalid("no settings to change"));
    }
    let mut settings = match Settings::load(path) {
        Ok((settings, _)) => settings,
        Err(error @ SettingsError::Newer { .. }) => return Err(error),
        Err(SettingsError::Read {
            path: read_path,
            message,
        }) => {
            return Err(invalid(format!(
                "{read_path} is not valid settings ({message}); fix it by hand first"
            )));
        }
        Err(error) => return Err(error),
    };

    for (key, raw) in changes {
        apply_change(&mut settings, key, raw)?;
    }
    settings.save(path)?;
    Ok(settings)
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::paths::Paths;
    use crate::windows_support::{has_owner_only_acl, set_acl_sddl_for_test};

    #[test]
    fn settings_acl_is_warned_about_and_retightened_by_save() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::for_home(home.path());
        Settings::default().save(&paths.settings_file).unwrap();
        assert!(has_owner_only_acl(&paths.config_dir, true));
        assert!(has_owner_only_acl(&paths.settings_file, false));
        let (_, warnings) = Settings::load(&paths.settings_file).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");

        set_acl_sddl_for_test(&paths.settings_file, "D:P(A;;FA;;;WD)").unwrap();
        assert!(!has_owner_only_acl(&paths.settings_file, false));
        let (_, warnings) = Settings::load(&paths.settings_file).unwrap();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("owner-only")),
            "{warnings:?}"
        );

        let settings = Settings {
            start_at_login: false,
            ..Settings::default()
        };
        settings.save(&paths.settings_file).unwrap();
        assert!(has_owner_only_acl(&paths.settings_file, false));
        let (loaded, warnings) = Settings::load(&paths.settings_file).unwrap();
        assert!(!loaded.start_at_login);
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}
