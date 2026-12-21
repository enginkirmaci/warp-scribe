//! The Settings view (T30 general/history/feedback/diagnostics and T31 the
//! dictation, injection and recognizer options).
//!
//! The page is the suite's list-and-detail shape: an app-owned section list
//! beside one scrolling column of kit settings rows. Every edit applies
//! immediately through `Host::apply_settings`; switches and segmented choices
//! send at once, text fields apply on Enter or blur, and an invalid value is
//! refused inline before anything is written. During a take only `keyterms` is
//! accepted (and forwarded live by the core); every other control is visibly
//! refused here as well, leaving the running settings and file untouched.
//!
//! Key replacement runs the free realtime handshake off the foreground thread
//! and calls `key::store` only after a valid result; the key value is never
//! shown, logged or stored in panel state. Diagnostics and addon checks run
//! through the `PanelServices` seam off the UI thread. On Windows the
//! Injection and Feedback panes describe the native SendInput/clipboard and
//! system-media routes instead of Linux-only behavior; the settings schema and
//! field set stay unchanged.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, FontWeight, IntoElement,
    KeyDownEvent, ScrollHandle, SharedString, Window, div, px,
};
use gpui_kit::component::input::{InputEvent, InputState};
use warp_scribe_core::doctor::{Level, Report};
use warp_scribe_core::key;
use warp_scribe_core::settings as core_settings;
use warp_scribe_core::settings::{DictationMode, Engine, InjectMode, Settings};
use warp_scribe_core::shortcut::Shortcut;
use warp_scribe_core::whisper::{VULKAN_AVAILABLE, WhisperModel};
use warpui_kit_core::palette;
use warpui_kit_core::settings as kit;
use warpui_kit_core::shell;
use warpui_kit_core::{field, scroll};

use super::widgets::{keyboard_button, keyboard_segmented};
use super::window::MainWindow;
use crate::host::{Host, MainSection};
use crate::panel::{KeyJobOutcome, ModelStatusView, run_key_job};
use crate::theme;

/// The clipboard disclosure shown on the Injection pane.
#[cfg(not(windows))]
pub const CLIPBOARD_NOTE: &str = "T06 Option A (owner-approved for v0.1): no-input-context and focus-loss cases are clipboard-only, and the Clipboard injection mode copies every finished take once at stop without touching fcitx5. No synthetic key chord is sent, so `clipboard = restore` and `paste_settle_ms` are guarded-paste-only and currently inert; the transcript stays on the clipboard.";
#[cfg(windows)]
pub const CLIPBOARD_NOTE: &str = "Windows insertion: when target-guarded Unicode SendInput cannot finish, the uncommitted remainder is copied to the clipboard once for you to paste yourself. The Clipboard injection mode skips SendInput entirely and copies the finished transcript once at stop. Warp Scribe never sends a synthetic paste chord. `clipboard = restore` and `paste_settle_ms` are inert and never restore or paste; the copied transcript stays on the clipboard.";
/// The guarded-paste-only / inert wording for `paste_settle_ms`.
#[cfg(not(windows))]
pub const PASTE_SETTLE_DESC: &str = "Guarded-paste-only and currently inert: under the v0.1 clipboard-only route no synthetic paste is sent, so this delay is not used.";
#[cfg(windows)]
pub const PASTE_SETTLE_DESC: &str = "Inert on Windows: no synthetic paste is sent and no clipboard settle delay is used; the fallback only copies the uncommitted remainder once.";

/// The honest two-engine disclosure shown at the top of the Dictation pane.
pub const PROVIDER_NOTE: &str = "Two selectable engines. ElevenLabs Scribe (cloud) sends dictation audio to ElevenLabs and needs an API key; if the server rejects the configured model as unavailable, a live take retries once with scribe_v2_realtime and batch dictation or retries use scribe_v3, then scribe_v2, and the background filter, multilang mode and keepalive options are Scribe v3 Live only and are omitted on the fallback model. Whisper (local) runs in-process on this machine, needs no API key, never sends dictation audio over the network, and uses selectable pinned q8_0/q5_0 models: Medium q8_0 by default (about 0.8 GB), plus Medium q5_0, Large v3 Turbo q5_0 and Small q8_0. A model is downloaded only when you ask.";
/// The engine selector's description: what each choice requires.
pub const ENGINE_ROW_DESC: &str = "Applies to the next take. Cloud uses ElevenLabs Scribe and the API key; local runs Whisper Medium in-process on this machine with no API key and never sends dictation audio over the network.";
/// The Live/Batch selector's description: how each mode transcribes a take.
pub const DICTATION_MODE_DESC: &str = "Live transcribes while you speak and inserts committed text as you go. Batch records the whole take and transcribes it once after stop: there is no live preview or live insertion, and the batch options apply instead of the live-only ones.";
/// Shown for the cloud engine while batch mode is selected.
pub const CLOUD_BATCH_NOTE: &str = "Cloud batch sends the recording once after stop to Scribe batch: scribe_v3, falling back to scribe_v2 when v3 is rejected as unavailable. Removing filler words and writing numbers as digits are on by default; audio-event tags are off by default so transcripts stay clean. The v2 fallback ignores the numbers format.";
/// Shown for the local engine while batch mode is selected.
pub const WHISPER_BATCH_NOTE: &str = "Local batch transcribes the whole recording once after stop with the configured final beam (default 5). The Scribe-only batch options do not apply to Whisper.";
/// Shown on the Injection pane while batch mode is selected.
pub const BATCH_INJECT_NOTE: &str = "Live preedit and Hold live apply to live mode only: batch mode has no live transcript, so the finished text is inserted or copied once at stop.";
/// Shown on the Injection pane when the Clipboard mode is selected.
pub const CLIPBOARD_INJECT_NOTE: &str = "Clipboard mode never types or pastes: it records the take, keeps live partials overlay-only, and copies the finished transcript to the clipboard once at stop. No SendInput, synthetic keys or paste are used.";
/// Shown on the Injection pane when the Overlay mode is selected.
pub const OVERLAY_INJECT_NOTE: &str = "Overlay mode never types or pastes: it records the take, auto-copies the finished transcript to the clipboard once at stop, and shows it on the overlay with Copy and New dictation actions. The microphone button is visible as soon as overlay mode is selected and returns whenever the overlay is idle. Hovering never opens it. When a finished result is collapsed, click the microphone to expand the card again; click the idle microphone to start dictation, or on Windows drag it to move it elsewhere on the screen. New dictation starts a new take. While dictating, the overlay shows an X at the right edge: clicking it cancels the take immediately without transcribing, copying or writing history. While local Whisper is transcribing, the X cancels that finalisation instead and returns to the microphone.";
/// The overlay_collapse_secs row description.
pub const OVERLAY_COLLAPSE_DESC: &str = "2–120 seconds a finished overlay-mode card stays expanded before it collapses to the persistent microphone button. The microphone is also shown at startup while overlay mode is selected. Hovering never opens it; click a collapsed result microphone to expand the result again, click the idle microphone to start dictation, or drag it on Windows to reposition it. New dictation starts a new take. Applies to the next finished overlay take.";
/// The retry-only local fallback copy for the cloud engine.
pub const FALLBACK_TO_LOCAL_DESC: &str = "Off by default. Only affects retry of a failed cloud take (UI Retry / retry-last): when the verified local Whisper Medium model is ready, that retry runs locally. There is no mid-take switch and no take-start fallback; if the local retry also fails, the WAV stays spooled and no automatic cloud retry happens.";
/// Shown while the cloud engine is selected and no key is present.
pub const CLOUD_MISSING_KEY_HINT: &str = "Cloud dictation needs an ElevenLabs API key; add or verify it in Settings → General (or ELEVENLABS_API_KEY).";
/// Language copy for the local engine. This is a separate setting from the
/// cloud `language`; switching engines never overwrites the other value.
pub const WHISPER_LANGUAGE_DESC: &str = "Whisper's own language, separate from the ElevenLabs language. `auto` lets Whisper detect the language; a 2–3 letter code such as `tr` pins it.";
/// Keyterms copy for the local engine.
pub const WHISPER_KEYTERMS_DESC: &str = "Comma-separated names, products or jargon used as Whisper initial-prompt hotwords. Up to 100 terms, 50 characters each and 1000 characters total. Applying keyterms during a take is sent live; local hotwords do not incur the Scribe keyterm surcharge.";
/// The local model selector's description. Recommended performance options
/// are named explicitly.
pub const WHISPER_MODEL_DESC: &str = "Which pinned whisper.cpp model runs locally. Medium q8_0 (default) is the original pinned accuracy baseline. For better performance on a slow 15 W laptop the recommended order is: Medium q5_0 (less memory traffic, close accuracy), then Small q8_0 (the fastest, clearly less accurate, recommended only when speed matters more than accuracy). Large v3 Turbo q5_0 has the heaviest encoder and is usually slower on short takes; it is the accuracy choice for long recordings. Each model downloads separately only when you click Download.";
/// The local thread-count row description.
pub const WHISPER_THREADS_DESC: &str = "Worker threads for local inference: `auto` (default; all logical CPUs capped at 16) or 1–16. On hybrid 15 W U-series laptops (for example i7-1355U with 2 P-cores and 8 E-cores) the recommended starting point for better performance is 6–8 threads instead of auto's 12, which can oversubscribe the cores and hit the thermal limit. Try 8, then 6, then auto. Applies to the next take.";
/// The local final-beam row description.
pub const WHISPER_BEAM_DESC: &str = "Beam search width for local final transcription: 1–8, default 5. The recommended performance setting on a slow CPU is 1–2 (lower is faster; 5 favours accuracy). Live previews always use beam 1. Applies to the next take.";
/// The short-audio encoder window description.
pub const WHISPER_ADAPTIVE_AUDIO_CTX_DESC: &str = "On: recordings shorter than 30 seconds encode only as much audio as they contain plus a small margin instead of the full 30-second window — recommended for better performance on short takes (up to about 3x less encoder work on 5–10 second audio). Off (default): always encode the full 30-second window. Takes longer than 30 seconds are chunked by whisper.cpp and are unaffected. Slight accuracy risk on very short clips; applies to the next take.";
/// The local device row description when this build has the Vulkan backend.
pub const WHISPER_DEVICE_DESC: &str = "CPU is the default and the most reliable choice. Vulkan runs inference on the GPU (on a laptop with integrated graphics that is the Intel Iris Xe/UHD device; the model fits in 32 GB RAM). On a 15 W U-series laptop the integrated GPU shares memory bandwidth and the power budget with the CPU, so it may be faster or slower than CPU: test both on your machine. If the GPU context cannot be created, inference automatically falls back to CPU.";
/// The local device row description when this build has no Vulkan backend.
pub const WHISPER_DEVICE_UNAVAILABLE_DESC: &str = "CPU is the default and the most reliable choice. This build has no Vulkan backend, so GPU (Vulkan) cannot be used and selecting it falls back to CPU. Build with `cargo build --features vulkan` (Vulkan headers and glslc required) to enable the Intel integrated GPU option; on a 15 W U-series laptop the GPU may still be faster or slower than CPU, so test both.";
/// The power-profile guidance shown with the local performance settings.
pub const WHISPER_POWER_NOTE: &str = "Performance tip: local inference is CPU/GPU work inside this app. For better performance keep the laptop plugged in and select the operating system's performance power profile; Warp Scribe never changes OS power settings.";
/// The local model card's static description.
pub const MODEL_CARD_DESC: &str = "Pinned whisper.cpp model file for the selected model: Medium q8_0 (default, about 0.8 GB), Medium q5_0 (about 0.5 GB), Large v3 Turbo q5_0 (about 0.6 GB) or Small q8_0 (about 0.3 GB). No model is bundled; the download starts only when you click the button and finishes with a size and checksum check.";
/// Local missing-model hints, shown until the model is verified ready.
pub const LOCAL_MODEL_MISSING_HINT: &str = "Local dictation needs the selected Whisper model; use Download below (or place its pinned file in ~/.warp/scribe/models/). No API key is needed.";
pub const LOCAL_MODEL_INVALID_HINT: &str =
    "Local dictation needs a valid selected Whisper model; retry the download below.";
pub const LOCAL_MODEL_DOWNLOADING_HINT: &str = "Local dictation needs the selected Whisper model; a partial download is present but not verified yet. Finish or restart it with Download.";

#[cfg(windows)]
const WINDOWS_START_AT_LOGIN_DESC: &str = "Start Warp Scribe in the background when you sign in to Windows by launching the current executable with --background. Off removes the per-user startup entry. Takes effect live.";
#[cfg(windows)]
const WINDOWS_KEY_HELP: &str = "A new key is verified in memory with the free realtime handshake (no audio upload) before it is stored in Warp Scribe's private key file, protected for your Windows user account with DPAPI. It is never displayed again.";
#[cfg(windows)]
const WINDOWS_INJECT_MODE_DESC: &str = "How committed text reaches the focused app on Windows. Auto types final committed segments with Unicode SendInput while the original target window still has focus and falls back to one clipboard copy when it cannot. Live uses that target-guarded insertion while speaking; deferred holds the text until stop and inserts it once only if the original target is still focused. Clipboard records the whole take and copies the finished transcript once at stop without calling SendInput. Overlay does the same copy and shows the transcript on the interactive overlay with Copy and New dictation buttons, collapsing to a microphone after the configured timeout; that microphone is also visible at startup whenever overlay mode is selected. Hovering never opens the card; click a collapsed result microphone to expand it, click the idle microphone to start dictation, or drag it to move the overlay. While overlay dictation is recording, its right-hand X cancels the take without transcribing or copying; when local Whisper is transcribing, the X cancels that finalisation and returns to the microphone. A refused or failed insertion copies the uncommitted remainder once; no mode pastes or restores the clipboard.";
#[cfg(windows)]
const WINDOWS_BATCH_INJECT_MODE_DESC: &str = "How batch text reaches the focused app on Windows: batch inserts once at stop, so Auto, Live and Deferred all take the deferred end-of-take path. That path types with target-guarded Unicode SendInput while the original target window still has focus and copies the uncommitted remainder once when it cannot. Clipboard and Overlay copy the finished transcript once at stop without calling SendInput; Overlay shows it on the interactive overlay. No mode pastes or restores the clipboard.";
#[cfg(not(windows))]
const BATCH_INJECT_MODE_DESC: &str = "How batch text reaches the focused app: batch inserts once at stop, so Auto, Live and Deferred all take the deferred end-of-take path: one token-checked fcitx5 insertion when the target token is still current, or one clipboard copy when no input context is available or focus was lost. Clipboard and Overlay copy once at stop and never insert through fcitx5. No mode pastes.";
#[cfg(windows)]
const WINDOWS_LIVE_PREEDIT_DESC: &str = "Unsupported and inert on Windows: volatile partial transcripts appear in the Warp Scribe overlay only, never as in-target preedit. Committed final segments still type live; the switch value is retained without effect on insertion.";
#[cfg(windows)]
const WINDOWS_COMMIT_TIMEOUT_DESC: &str = "100–5000. Reserved commit timeout in milliseconds for compatibility with the shared settings schema. Native Windows insertion uses the target guard and SendInput, so this value does not change insertion timing.";
#[cfg(windows)]
const WINDOWS_CLIPBOARD_DESC: &str = "keep leaves the copied transcript on the clipboard after a fallback copy. restore is inert on Windows: no paste or restore is attempted, so the copied transcript stays on the clipboard.";
#[cfg(windows)]
const WINDOWS_TONES_DESC: &str = "Play the generated start/stop/error cues through Windows audio output. An unavailable output device is non-fatal.";
#[cfg(windows)]
const WINDOWS_PAUSE_MEDIA_DESC: &str = "Best-effort: pause playing Windows media sessions that expose reliable system media controls while a dictation runs, and resume them afterwards when possible. Unsupported or unavailable players are left alone and device volume is never changed. Off disables pausing; a leftover crash ticket is still recovered on start.";
#[cfg(windows)]
const WINDOWS_HELD_PLAYERS_DESC: &str = "Media sessions currently held by the pause ticket (identity and mode only; device volume is never exposed). Unsupported or unavailable players are left alone. State updates after a take and after Resume.";

/// The local model choices, in the card's order. Values match
/// `WhisperModel::as_str` and the selector labels stay short enough for one
/// segmented row.
const WHISPER_MODEL_CHOICES: &[(&str, &str)] = &[
    ("medium_q8_0", "Medium q8_0"),
    ("medium_q5_0", "Medium q5_0"),
    ("large_v3_turbo_q5_0", "Turbo q5_0"),
    ("small_q8_0", "Small q8_0"),
];

/// The local inference device choices; values match `WhisperDevice::as_str`.
const WHISPER_DEVICE_CHOICES: &[(&str, &str)] = &[("cpu", "CPU"), ("vulkan", "GPU (Vulkan)")];

/// The Settings page's sections, in list order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Dictation,
    Injection,
    History,
    Feedback,
    Diagnostics,
}

impl SettingsSection {
    pub const ALL: [SettingsSection; 6] = [
        SettingsSection::General,
        SettingsSection::Dictation,
        SettingsSection::Injection,
        SettingsSection::History,
        SettingsSection::Feedback,
        SettingsSection::Diagnostics,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Dictation => "Dictation",
            Self::Injection => "Injection",
            Self::History => "History",
            Self::Feedback => "Feedback",
            Self::Diagnostics => "Diagnostics",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::General => "App, key and shared controls",
            Self::Dictation => "Recognizer and provider options",
            Self::Injection => "Insertion, focus and clipboard",
            Self::History => "Recording history and retention",
            Self::Feedback => "Tones, media and held players",
            Self::Diagnostics => "Doctor checks and hints",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Dictation => "dictation",
            Self::Injection => "injection",
            Self::History => "history",
            Self::Feedback => "feedback",
            Self::Diagnostics => "diagnostics",
        }
    }

    fn focus_key(self) -> &'static str {
        match self {
            Self::General => "section:general",
            Self::Dictation => "section:dictation",
            Self::Injection => "section:injection",
            Self::History => "section:history",
            Self::Feedback => "section:feedback",
            Self::Diagnostics => "section:diagnostics",
        }
    }
}

/// Diagnostics state rendered in the Diagnostics section.
#[derive(Default)]
pub struct DoctorUi {
    pub report: Option<Report>,
    pub busy: bool,
    pub error: Option<String>,
    pub started: bool,
}

/// The local Whisper Medium model card's UI state. `status` is seeded through
/// `PanelServices::model_status` off the foreground thread; the UI never reads
/// the filesystem or hashes the model.
#[derive(Default)]
pub struct ModelCardUi {
    pub status: Option<ModelStatusView>,
    /// Which model the cached `status` belongs to. A status for another model
    /// is never displayed as the selected model's state.
    pub status_model: Option<WhisperModel>,
    pub busy: bool,
    pub error: Option<String>,
    pub status_loading: bool,
    pub status_generation: u64,
    pub last_engine: Option<Engine>,
    pub last_model: Option<WhisperModel>,
    pub refresh_due: bool,
}

/// The app-owned state of the Settings view.
pub struct SettingsUi {
    pub section: SettingsSection,
    pub scroll: ScrollHandle,
    pub focus: BTreeMap<&'static str, FocusHandle>,
    // text fields
    pub model: Entity<InputState>,
    pub language: Entity<InputState>,
    pub whisper_language: Entity<InputState>,
    pub whisper_threads: Entity<InputState>,
    pub whisper_beam: Entity<InputState>,
    pub vad: Entity<InputState>,
    pub keyterms: Entity<InputState>,
    pub secondary_languages: Entity<InputState>,
    pub keepalive: Entity<InputState>,
    pub commit_timeout: Entity<InputState>,
    pub paste_settle: Entity<InputState>,
    pub overlay_collapse: Entity<InputState>,
    pub max_session: Entity<InputState>,
    pub retention_days: Entity<InputState>,
    pub retention_entries: Entity<InputState>,
    pub key_input: Entity<InputState>,
    // inline state
    pub errors: BTreeMap<&'static str, String>,
    pub refusal: Option<String>,
    pub host_error: Option<String>,
    pub host_notice: Option<String>,
    pub last_attempted: Option<&'static str>,
    pub last_host_error: Option<String>,
    pub last_host_notice: Option<String>,
    pub last_seen_settings: Option<Settings>,
    pub sync_needed: bool,
    pub key_clear_pending: bool,
    // key presence/verification (never the key value)
    pub key_present: bool,
    pub key_source: Option<String>,
    pub key_warnings: Vec<String>,
    pub key_busy: bool,
    pub key_verified: Option<String>,
    pub key_error: Option<String>,
    pub key_notice: Option<String>,
    // selectable dictation shortcut (press-and-record control)
    pub shortcut_capturing: bool,
    pub shortcut_error: Option<String>,
    // local Whisper Medium model card
    pub model_card: ModelCardUi,
    pub host_was_in_settings: bool,
    // diagnostics
    pub doctor: DoctorUi,
}

/// Spawn a blocking/expensive job on the background executor and poll its
/// result from the GPUI foreground on a timer. This follows the suite rule for
/// this GPUI revision: foreground tasks are not woken by cross-thread channel
/// completion, so the foreground loop is a timer pump like the host's own.
pub(super) fn spawn_polled<T, J, D>(cx: &mut Context<MainWindow>, job: J, done: D)
where
    T: Send + 'static,
    J: FnOnce() -> T + Send + 'static,
    D: FnOnce(&mut MainWindow, T, &mut Context<MainWindow>) + 'static,
{
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let worker_slot = Arc::clone(&slot);
    cx.background_executor()
        .spawn(async move {
            let result = job();
            *worker_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
        })
        .detach();
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            let result = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(result) = result {
                let _ = this.update(cx, |this, cx| {
                    done(this, result, cx);
                    cx.notify();
                });
                break;
            }
        }
    })
    .detach();
}

/// The host data SettingsUi needs at construction, read before the mutable
/// window context is borrowed.
pub struct SettingsSeed {
    settings: Settings,
    key_present: bool,
    key_source: Option<String>,
    key_warnings: Vec<String>,
}

impl SettingsSeed {
    pub fn from_host(host: &Host) -> Self {
        let settings = host.settings().clone();
        let (key_present, key_source, key_warnings) = match host.environment() {
            Some(environment) => {
                let loaded = key::load(&environment.paths, &environment.env);
                (loaded.present(), loaded.source_line(), loaded.warnings)
            }
            None => (
                host.settings_snapshot()
                    .map(|snapshot| snapshot.key_present)
                    .unwrap_or(false),
                None,
                Vec::new(),
            ),
        };
        Self {
            settings,
            key_present,
            key_source,
            key_warnings,
        }
    }
}

impl SettingsUi {
    pub fn new(seed: SettingsSeed, window: &mut Window, cx: &mut Context<MainWindow>) -> Self {
        let SettingsSeed {
            settings,
            key_present,
            key_source,
            key_warnings,
        } = seed;
        let model = make_input(window, cx, settings.model.clone(), "scribe_v3_live");
        let language = make_input(window, cx, settings.language.clone(), "auto or tr");
        let whisper_language =
            make_input(window, cx, settings.whisper_language.clone(), "auto or tr");
        let whisper_threads =
            make_input(window, cx, settings.whisper_threads.clone(), "auto or 1–16");
        let whisper_beam = make_input(window, cx, settings.whisper_beam.to_string(), "1–8");
        let vad = make_input(
            window,
            cx,
            settings.vad_silence_threshold_secs.to_string(),
            "0.192–3.0",
        );
        let keyterms = make_input(
            window,
            cx,
            settings.keyterms.join(", "),
            "name, product, jargon",
        );
        let secondary_languages = make_input(
            window,
            cx,
            settings.secondary_languages.join(", "),
            "en, de, fr",
        );
        let keepalive = make_input(
            window,
            cx,
            settings.keepalive_interval_ms.to_string(),
            "0 (off) or 500–10000",
        );
        let commit_timeout = make_input(
            window,
            cx,
            settings.commit_timeout_ms.to_string(),
            "100–5000",
        );
        let paste_settle = make_input(window, cx, settings.paste_settle_ms.to_string(), "250");
        let overlay_collapse = make_input(
            window,
            cx,
            settings.overlay_collapse_secs.to_string(),
            "2–120",
        );
        let max_session = make_input(window, cx, settings.max_session_secs.to_string(), "600");
        let retention_days = make_input(
            window,
            cx,
            settings.history_retention_days.to_string(),
            "1–3650",
        );
        let retention_entries = make_input(
            window,
            cx,
            settings.history_retention_entries.to_string(),
            "1–100000",
        );
        let key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste a new ElevenLabs API key")
                .masked(true)
        });

        let mut focus = BTreeMap::new();
        for key in [
            "section:general",
            "section:dictation",
            "section:injection",
            "section:history",
            "section:feedback",
            "section:diagnostics",
            "segment:engine",
            "segment:dictation_mode",
            "segment:commit",
            "segment:batch_numbers_format",
            "segment:whisper_model",
            "segment:whisper_device",
            "segment:inject",
            "segment:clipboard",
            "model_download",
            "open_onboarding",
            "open_history",
            "open_diagnostics",
            "doctor_refresh",
            "resume_media",
            "verify_current_key",
            "verify_save_key",
            "continue_setup",
            "shortcut_capture",
            "shortcut_record",
            "shortcut_reset",
        ] {
            focus.insert(key, cx.focus_handle());
        }

        Self {
            section: SettingsSection::General,
            scroll: ScrollHandle::new(),
            focus,
            model,
            language,
            whisper_language,
            whisper_threads,
            whisper_beam,
            vad,
            keyterms,
            secondary_languages,
            keepalive,
            commit_timeout,
            paste_settle,
            overlay_collapse,
            max_session,
            retention_days,
            retention_entries,
            key_input,
            errors: BTreeMap::new(),
            refusal: None,
            host_error: None,
            host_notice: None,
            last_attempted: None,
            last_host_error: None,
            last_host_notice: None,
            last_seen_settings: Some(settings),
            sync_needed: false,
            key_clear_pending: false,
            key_present,
            key_source,
            key_warnings,
            key_busy: false,
            key_verified: None,
            key_error: None,
            key_notice: None,
            shortcut_capturing: false,
            shortcut_error: None,
            model_card: ModelCardUi::default(),
            host_was_in_settings: true,
            doctor: DoctorUi::default(),
        }
    }

    fn text_field_list(&self) -> Vec<(&'static str, Entity<InputState>)> {
        vec![
            ("model", self.model.clone()),
            ("language", self.language.clone()),
            ("whisper_language", self.whisper_language.clone()),
            ("whisper_threads", self.whisper_threads.clone()),
            ("whisper_beam", self.whisper_beam.clone()),
            ("vad_silence_threshold_secs", self.vad.clone()),
            ("keyterms", self.keyterms.clone()),
            ("secondary_languages", self.secondary_languages.clone()),
            ("keepalive_interval_ms", self.keepalive.clone()),
            ("commit_timeout_ms", self.commit_timeout.clone()),
            ("paste_settle_ms", self.paste_settle.clone()),
            ("overlay_collapse_secs", self.overlay_collapse.clone()),
            ("max_session_secs", self.max_session.clone()),
            ("history_retention_days", self.retention_days.clone()),
            ("history_retention_entries", self.retention_entries.clone()),
            ("api_key", self.key_input.clone()),
        ]
    }
}

fn make_input(
    window: &mut Window,
    cx: &mut Context<MainWindow>,
    value: impl Into<SharedString>,
    placeholder: &'static str,
) -> Entity<InputState> {
    let value = value.into();
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value)
            .placeholder(placeholder)
    })
}

/// Validate one wire value for a settings key, returning the canonical string
/// sent to `Host::apply_settings`. These are the same core validators the
/// controller applies, so the inline message and the core refusal agree.
pub fn validate_setting(key: &str, raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let whole = |name: &str| -> Result<u64, String> {
        raw.parse::<u64>()
            .map_err(|_| format!("{name} must be a whole number, not `{raw}`"))
    };
    match key {
        "engine" => core_settings::validate_engine(raw),
        "dictation_mode" => core_settings::validate_dictation_mode(raw),
        "batch_numbers_format" => core_settings::validate_batch_numbers_format(raw),
        "model" => core_settings::validate_model(raw),
        "language" => core_settings::validate_language(raw),
        "whisper_language" => core_settings::validate_language(raw),
        "whisper_model" => core_settings::validate_whisper_model(raw),
        "whisper_threads" => core_settings::validate_whisper_threads(raw),
        "whisper_beam" => {
            core_settings::validate_whisper_beam(whole(key)?).map(|value| value.to_string())
        }
        "whisper_device" => core_settings::validate_whisper_device(raw),
        "shortcut" => core_settings::validate_shortcut(raw),
        "commit" => core_settings::validate_commit(raw),
        "vad_silence_threshold_secs" => {
            let number: f64 = raw
                .parse()
                .map_err(|_| format!("{key} must be a number, not `{raw}`"))?;
            core_settings::validate_vad(number).map(|value| value.to_string())
        }
        "keyterms" => {
            let terms = split_list(raw);
            core_settings::validate_keyterms(&terms).map(|terms| terms.join(","))
        }
        "secondary_languages" => {
            let terms = split_list(raw);
            core_settings::validate_secondary_languages(&terms).map(|terms| terms.join(","))
        }
        "keepalive_interval_ms" => {
            core_settings::validate_keepalive(whole(key)?).map(|value| value.to_string())
        }
        "commit_timeout_ms" => {
            core_settings::validate_commit_timeout(whole(key)?).map(|value| value.to_string())
        }
        "paste_settle_ms" => whole(key).map(|value| value.to_string()),
        "max_session_secs" => {
            core_settings::validate_max_session_secs(whole(key)?).map(|value| value.to_string())
        }
        "overlay_collapse_secs" => core_settings::validate_overlay_collapse_secs(whole(key)?)
            .map(|value| value.to_string()),
        "history_retention_days" => {
            core_settings::validate_retention_days(whole(key)?).map(|value| value.to_string())
        }
        "history_retention_entries" => {
            let value = usize::try_from(whole(key)?)
                .map_err(|_| format!("{key} is outside the supported range"))?;
            core_settings::validate_retention_entries(value).map(|value| value.to_string())
        }
        "start_at_login"
        | "close_to_tray"
        | "show_popup"
        | "reduce_motion"
        | "whisper_adaptive_audio_ctx"
        | "fallback_to_local"
        | "batch_no_verbatim"
        | "batch_tag_audio_events"
        | "filter_background_audio"
        | "multilang_mode"
        | "reconnect_context"
        | "live_preedit"
        | "hold_live"
        | "history"
        | "tones"
        | "pause_media" => match raw.to_ascii_lowercase().as_str() {
            "true" => Ok("true".to_string()),
            "false" => Ok("false".to_string()),
            other => Err(format!("{key} must be `true` or `false`, not `{other}`")),
        },
        "inject" | "clipboard" => Ok(raw.to_string()),
        other => Err(format!("unknown setting `{other}`")),
    }
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// The short human summary of a doctor report.
pub fn doctor_summary(report: &Report) -> String {
    let (ok, warn, fail) = report.counts();
    if report.failed() {
        format!("Doctor found problems: {fail} failure(s), {warn} warning(s), {ok} ok.")
    } else if warn > 0 {
        format!("Doctor passed with {warn} warning(s) ({ok} ok).")
    } else {
        format!("Doctor passed: {ok} check(s) ok.")
    }
}

/// Rendered doctor checks, readable as level / id / message / hint.
pub fn render_doctor_checks(report: &Report, prefix: &'static str) -> AnyElement {
    let mut list = div()
        .debug_selector(move || format!("{prefix}-checks"))
        .flex()
        .flex_col()
        .w_full()
        .min_w_0();
    for check in &report.checks {
        let ink = match check.level {
            Level::Ok => palette::SUCCESS_BRIGHT,
            Level::Warn => palette::WARN,
            Level::Fail => palette::DANGER,
        };
        let level_sel = format!("{prefix}-level-{}", check.id);
        let check_sel = format!("{prefix}-check-{}", check.id);
        let mut item = div()
            .id(SharedString::from(format!("{prefix}-row-{}", check.id)))
            .debug_selector(move || check_sel.clone())
            .flex()
            .flex_col()
            .gap_0p5()
            .w_full()
            .min_w_0()
            .py_1p5()
            .border_t_1()
            .border_color(theme::border_light())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(move || level_sel.clone())
                            .flex_shrink_0()
                            .text_size(px(theme::font_meta()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child(check.level.as_str().to_uppercase()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(theme::code_font())
                            .text_size(px(theme::font_mono_meta()))
                            .text_color(theme::text_muted())
                            .child(check.id),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text())
                    .child(check.message.clone()),
            );
        if !check.hint.trim().is_empty() {
            item = item.child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(format!("Hint: {}", check.hint)),
            );
        }
        list = list.child(item);
    }
    list.into_any_element()
}

fn message_line(selector: SharedString, message: String, ink: gpui::Rgba) -> AnyElement {
    let sel = selector.to_string();
    div()
        .id(selector.clone())
        .debug_selector(move || sel.clone())
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .text_size(px(theme::font_meta()))
        .text_color(ink)
        .child(message)
        .into_any_element()
}

fn row_id(key: &str) -> SharedString {
    SharedString::from(format!("settings-row-{key}"))
}

// ---- interaction and background jobs ---------------------------------------

fn setting_bool(settings: &Settings, key: &str) -> bool {
    match key {
        "start_at_login" => settings.start_at_login,
        "close_to_tray" => settings.close_to_tray,
        "show_popup" => settings.show_popup,
        "reduce_motion" => settings.reduce_motion,
        "fallback_to_local" => settings.fallback_to_local,
        "batch_no_verbatim" => settings.batch_no_verbatim,
        "batch_tag_audio_events" => settings.batch_tag_audio_events,
        "filter_background_audio" => settings.filter_background_audio,
        "multilang_mode" => settings.multilang_mode,
        "reconnect_context" => settings.reconnect_context,
        "live_preedit" => settings.live_preedit,
        "hold_live" => settings.hold_live,
        "history" => settings.history,
        "tones" => settings.tones,
        "pause_media" => settings.pause_media,
        _ => false,
    }
}

fn setting_string(settings: &Settings, key: &str) -> String {
    match key {
        "engine" => settings.engine.as_str().to_string(),
        "dictation_mode" => settings.dictation_mode.as_str().to_string(),
        "batch_numbers_format" => settings.batch_numbers_format.as_str().to_string(),
        "whisper_model" => settings.whisper_model.as_str().to_string(),
        "whisper_device" => settings.whisper_device.as_str().to_string(),
        "commit" => settings.commit.clone(),
        "inject" => settings.inject.as_str().to_string(),
        "clipboard" => settings.clipboard.as_str().to_string(),
        _ => String::new(),
    }
}

fn display_value(settings: &Settings, key: &str) -> String {
    match key {
        "engine" => settings.engine.as_str().to_string(),
        "dictation_mode" => settings.dictation_mode.as_str().to_string(),
        "batch_numbers_format" => settings.batch_numbers_format.as_str().to_string(),
        "model" => settings.model.clone(),
        "language" => settings.language.clone(),
        "whisper_language" => settings.whisper_language.clone(),
        "whisper_threads" => settings.whisper_threads.clone(),
        "whisper_beam" => settings.whisper_beam.to_string(),
        "vad_silence_threshold_secs" => settings.vad_silence_threshold_secs.to_string(),
        "keyterms" => settings.keyterms.join(", "),
        "secondary_languages" => settings.secondary_languages.join(", "),
        "keepalive_interval_ms" => settings.keepalive_interval_ms.to_string(),
        "commit_timeout_ms" => settings.commit_timeout_ms.to_string(),
        "paste_settle_ms" => settings.paste_settle_ms.to_string(),
        "overlay_collapse_secs" => settings.overlay_collapse_secs.to_string(),
        "max_session_secs" => settings.max_session_secs.to_string(),
        "history_retention_days" => settings.history_retention_days.to_string(),
        "history_retention_entries" => settings.history_retention_entries.to_string(),
        _ => String::new(),
    }
}

fn settings_error_selector(key: &'static str) -> SharedString {
    SharedString::from(format!("settings-error-{key}"))
}

impl MainWindow {
    /// Subscribe every settings text field: Enter and blur apply the typed
    /// value; the key field's Enter runs verify-and-save.
    pub(super) fn subscribe_settings_fields(&mut self, cx: &mut Context<Self>) {
        let fields = self.settings_ui.text_field_list();
        for (key, entity) in fields {
            if key == "api_key" {
                cx.subscribe(&entity, move |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.settings_start_verify_save_key(cx);
                    }
                })
                .detach();
            } else {
                cx.subscribe(&entity, move |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.settings_apply_text(key, cx);
                    }
                })
                .detach();
            }
        }
    }

    pub(super) fn sync_settings_from_host(&mut self, host: &Host) {
        let settings = host.settings().clone();
        if self.settings_ui.last_seen_settings.as_ref() != Some(&settings) {
            self.settings_ui.last_seen_settings = Some(settings);
            self.settings_ui.sync_needed = true;
        }
        if let Some(snapshot) = host.settings_snapshot() {
            if snapshot.key_present {
                self.settings_ui.key_present = true;
                self.onboarding_ui.key_present = true;
            } else if host.environment().is_none() {
                self.settings_ui.key_present = false;
                self.onboarding_ui.key_present = false;
            }
        }
        let host_error = host.settings_error().map(str::to_string);
        if host_error != self.settings_ui.last_host_error {
            self.settings_ui.last_host_error = host_error.clone();
            if let Some(error) = host_error {
                self.settings_ui.host_error = Some(error.clone());
                if let Some(key) = self.settings_ui.last_attempted {
                    self.settings_ui.errors.insert(key, error);
                }
            } else {
                self.settings_ui.host_error = None;
                if let Some(key) = self.settings_ui.last_attempted {
                    self.settings_ui.errors.remove(key);
                }
            }
        }
        let host_notice = host.settings_notice().map(str::to_string);
        if host_notice != self.settings_ui.last_host_notice {
            self.settings_ui.last_host_notice = host_notice.clone();
            self.settings_ui.host_notice = host_notice;
        }
        // Returning to Settings while the Dictation pane is the active one
        // counts as opening the pane again; the render pump starts the
        // off-foreground model status read (a Host method has no window
        // context to spawn one itself).
        let in_settings = host.section() == MainSection::Settings;
        if in_settings
            && !self.settings_ui.host_was_in_settings
            && self.settings_ui.section == SettingsSection::Dictation
        {
            self.settings_ui.model_card.refresh_due = true;
        }
        self.settings_ui.host_was_in_settings = in_settings;
    }

    /// Refresh text fields from the live settings document when it changed
    /// outside the field editor or after a successful apply.
    pub(super) fn settings_sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.sync_needed && !self.settings_ui.key_clear_pending {
            return;
        }
        let settings = self.host.read(cx).settings().clone();
        let sync = self.settings_ui.sync_needed;
        let clear_key = self.settings_ui.key_clear_pending;
        let fields = self.settings_ui.text_field_list();
        for (key, entity) in fields {
            if key == "api_key" {
                if clear_key {
                    entity.update(cx, |state, cx| state.set_value("", window, cx));
                }
                continue;
            }
            if !sync {
                continue;
            }
            let value = display_value(&settings, key);
            entity.update(cx, |state, cx| {
                if state.value().as_ref() != value {
                    state.set_value(value, window, cx);
                }
            });
        }
        if sync {
            self.settings_ui.sync_needed = false;
        }
        if clear_key {
            self.settings_ui.key_clear_pending = false;
        }
    }

    fn settings_field_entity(&self, key: &str) -> Option<Entity<InputState>> {
        let ui = &self.settings_ui;
        match key {
            "model" => Some(ui.model.clone()),
            "language" => Some(ui.language.clone()),
            "whisper_language" => Some(ui.whisper_language.clone()),
            "whisper_threads" => Some(ui.whisper_threads.clone()),
            "whisper_beam" => Some(ui.whisper_beam.clone()),
            "vad_silence_threshold_secs" => Some(ui.vad.clone()),
            "keyterms" => Some(ui.keyterms.clone()),
            "secondary_languages" => Some(ui.secondary_languages.clone()),
            "keepalive_interval_ms" => Some(ui.keepalive.clone()),
            "commit_timeout_ms" => Some(ui.commit_timeout.clone()),
            "paste_settle_ms" => Some(ui.paste_settle.clone()),
            "overlay_collapse_secs" => Some(ui.overlay_collapse.clone()),
            "max_session_secs" => Some(ui.max_session.clone()),
            "history_retention_days" => Some(ui.retention_days.clone()),
            "history_retention_entries" => Some(ui.retention_entries.clone()),
            "api_key" => Some(ui.key_input.clone()),
            _ => None,
        }
    }

    fn settings_apply_text(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(entity) = self.settings_field_entity(key) else {
            return;
        };
        let value = entity.read(cx).value().to_string();
        self.settings_apply_value(key, value, cx);
    }

    pub(super) fn settings_apply_bool(
        &mut self,
        key: &'static str,
        value: bool,
        cx: &mut Context<Self>,
    ) {
        self.settings_apply_value(key, value.to_string(), cx);
    }

    fn settings_apply_choice(
        &mut self,
        key: &'static str,
        choice: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.settings_apply_value(key, choice.to_string(), cx);
    }

    /// The one path every settings control writes through: mid-take refusal,
    /// inline validation, then `Host::apply_settings` (which queues the core's
    /// validate-then-save path off the foreground thread). A rejected value
    /// never reaches `apply_settings`.
    fn settings_apply_value(&mut self, key: &'static str, raw: String, cx: &mut Context<Self>) {
        let active = self.host.read(cx).snapshot().is_active();
        if active && key != "keyterms" {
            let message = format!(
                "`{key}` cannot be changed during a take; only keyterms is accepted live. The running settings and file are unchanged."
            );
            self.settings_ui.refusal = Some(message.clone());
            self.settings_ui.errors.insert(key, message);
            cx.notify();
            return;
        }
        if key == "whisper_model" && self.settings_ui.model_card.busy {
            let message = "Wait for the current model download to finish before switching models."
                .to_string();
            self.settings_ui.refusal = Some(message.clone());
            self.settings_ui.errors.insert(key, message);
            cx.notify();
            return;
        }
        match validate_setting(key, &raw) {
            Err(error) => {
                self.settings_ui.errors.insert(key, error);
                self.settings_ui.refusal = None;
                cx.notify();
            }
            Ok(canonical) => {
                self.settings_ui.errors.remove(key);
                self.settings_ui.refusal = None;
                self.settings_ui.last_attempted = Some(key);
                self.host.update(cx, |host, _| {
                    host.apply_settings(BTreeMap::from([(key.to_string(), canonical)]));
                });
                cx.notify();
            }
        }
    }

    pub(super) fn select_settings_section(
        &mut self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) {
        self.settings_ui.section = section;
        if section == SettingsSection::Diagnostics
            && !self.settings_ui.doctor.started
            && !self.settings_ui.doctor.busy
        {
            self.settings_refresh_doctor(cx);
        }
        if section == SettingsSection::Dictation {
            self.settings_refresh_model_status(cx);
        }
        cx.notify();
    }

    fn settings_start_verify_save_key(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.key_busy {
            return;
        }
        let candidate = self
            .settings_ui
            .key_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if candidate.is_empty() {
            self.settings_ui.key_error = Some("Enter an API key to verify and save.".to_string());
            self.settings_ui.key_notice = None;
            self.settings_ui.key_verified = None;
            cx.notify();
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.settings_ui.key_error =
                Some("The app data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.settings_ui.key_busy = true;
        self.settings_ui.key_error = None;
        self.settings_ui.key_notice = None;
        self.settings_ui.key_verified = None;
        cx.notify();
        spawn_polled(
            cx,
            move || {
                run_key_job(
                    services.as_ref(),
                    &environment.paths,
                    &environment.env,
                    Some(candidate),
                    true,
                )
            },
            |this, outcome, cx| this.finish_settings_key_job(outcome, true, cx),
        );
    }

    fn settings_start_verify_current_key(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.key_busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.settings_ui.key_error =
                Some("The app data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.settings_ui.key_busy = true;
        self.settings_ui.key_error = None;
        self.settings_ui.key_notice = None;
        self.settings_ui.key_verified = None;
        cx.notify();
        spawn_polled(
            cx,
            move || {
                run_key_job(
                    services.as_ref(),
                    &environment.paths,
                    &environment.env,
                    None,
                    false,
                )
            },
            |this, outcome, cx| this.finish_settings_key_job(outcome, false, cx),
        );
    }

    fn finish_settings_key_job(
        &mut self,
        outcome: KeyJobOutcome,
        save_flow: bool,
        cx: &mut Context<Self>,
    ) {
        self.settings_ui.key_busy = false;
        match outcome {
            KeyJobOutcome::Verified {
                model,
                stored,
                store_error,
                key_present,
                source_line,
                warnings,
            } => {
                self.settings_ui.key_present = key_present;
                self.settings_ui.key_source = source_line.clone();
                self.settings_ui.key_warnings = warnings.clone();
                self.onboarding_ui.key_present = key_present;
                self.onboarding_ui.key_source = source_line;
                self.onboarding_ui.key_warnings = warnings;
                if let Some(error) = store_error {
                    self.settings_ui.key_error = Some(format!(
                        "The key was verified but could not be saved: {error}"
                    ));
                    self.settings_ui.key_notice = None;
                    self.settings_ui.key_verified = None;
                } else if save_flow && stored {
                    let env_wins = self
                        .settings_ui
                        .key_source
                        .as_deref()
                        .is_some_and(|line| line.contains("environment"));
                    self.settings_ui.key_notice = Some(if env_wins {
                        format!(
                            "API key verified with {model} and saved to the key file. ELEVENLABS_API_KEY is set in the environment and still takes precedence."
                        )
                    } else {
                        format!("API key verified with {model} and saved. No audio was uploaded.")
                    });
                    self.settings_ui.key_error = None;
                    self.settings_ui.key_verified = Some(model);
                    self.settings_ui.key_clear_pending = true;
                    self.onboarding_ui.key_verified = self.settings_ui.key_verified.clone();
                    self.onboarding_ui.key_notice = self.settings_ui.key_notice.clone();
                    self.onboarding_ui.key_error = None;
                    self.onboarding_ui.key_clear_pending = true;
                } else {
                    self.settings_ui.key_notice = Some(format!(
                        "Current key verified with {model}. No audio was uploaded."
                    ));
                    self.settings_ui.key_error = None;
                    self.settings_ui.key_verified = Some(model);
                }
            }
            KeyJobOutcome::Refused(reason) => {
                self.settings_ui.key_error = Some(reason);
                self.settings_ui.key_notice = None;
                self.settings_ui.key_verified = None;
            }
        }
        cx.notify();
    }

    fn settings_refresh_doctor(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.doctor.busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.settings_ui.doctor.error =
                Some("Diagnostics need the app's data folder.".to_string());
            self.settings_ui.doctor.started = true;
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.settings_ui.doctor.busy = true;
        self.settings_ui.doctor.error = None;
        self.settings_ui.doctor.started = true;
        cx.notify();
        spawn_polled(
            cx,
            move || services.doctor(&environment.env),
            |this, report, cx| {
                this.settings_ui.doctor.report = Some(report);
                this.settings_ui.doctor.busy = false;
                this.settings_ui.doctor.error = None;
                cx.notify();
            },
        );
    }

    /// Read the local model status off the foreground thread. The read may
    /// hash the model file once per process, so it always runs through
    /// `PanelServices::model_status` on the background executor.
    fn settings_refresh_model_status(&mut self, cx: &mut Context<Self>) {
        let card = &self.settings_ui.model_card;
        if card.busy || card.status_loading {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            let model = self.host.read(cx).settings().whisper_model;
            self.settings_ui.model_card.status = Some(ModelStatusView::Invalid {
                reason: "the app data folder is unavailable".to_string(),
            });
            self.settings_ui.model_card.status_model = Some(model);
            self.settings_ui.model_card.status_loading = false;
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        let model = self.host.read(cx).settings().whisper_model;
        self.settings_ui.model_card.status_model = Some(model);
        let generation = self
            .settings_ui
            .model_card
            .status_generation
            .wrapping_add(1);
        self.settings_ui.model_card.status_generation = generation;
        self.settings_ui.model_card.status_loading = true;
        spawn_polled(
            cx,
            move || services.model_status_for(&environment.env, model),
            move |this, status, cx| {
                let card = &mut this.settings_ui.model_card;
                let selected = this.host.read(cx).settings().whisper_model;
                if card.status_generation == generation && selected == model {
                    card.status = Some(status);
                    card.status_model = Some(model);
                    card.status_loading = false;
                }
                cx.notify();
            },
        );
    }

    /// Whether the model card shows its Download action, whether the action is
    /// enabled, and the button's label. A ready model hides the action; while
    /// a download is running the action is disabled; after an error it offers
    /// a retry and is enabled again once the job has stopped.
    fn settings_model_download_view(&self) -> (bool, bool, &'static str) {
        let card = &self.settings_ui.model_card;
        if card.status.as_ref().is_some_and(ModelStatusView::is_ready) {
            return (false, false, "Download");
        }
        // `Downloading` alone can be a stale `.part` left by a crashed or
        // abandoned download, not this UI's job. Only our own busy flag
        // disables the action; otherwise Download/Retry stays enabled so the
        // user can restart it (download_model removes and restarts the
        // partial file).
        let label = if card.busy {
            "Downloading…"
        } else if card.error.is_some() {
            "Retry download"
        } else {
            "Download"
        };
        (true, !card.busy, label)
    }

    /// Explicit local model download. Never called automatically: only the
    /// model card's button reaches this. The blocking download runs on the
    /// background executor while a second background task samples
    /// `model_status` for `.part` progress; a foreground timer publishes the
    /// latest sample and stops when the download job finishes.
    fn settings_start_model_download(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.model_card.busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.settings_ui.model_card.error = Some(
                "The app data folder is unavailable, so the model cannot be downloaded."
                    .to_string(),
            );
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        let model = self.host.read(cx).settings().whisper_model;
        {
            let card = &mut self.settings_ui.model_card;
            card.busy = true;
            card.error = None;
            card.status_loading = false;
            card.status_generation = card.status_generation.wrapping_add(1);
        }
        cx.notify();

        let stop = Arc::new(AtomicBool::new(false));
        let latest: Arc<Mutex<Option<ModelStatusView>>> = Arc::new(Mutex::new(None));
        let result: Arc<Mutex<Option<Result<ModelStatusView, String>>>> =
            Arc::new(Mutex::new(None));

        let download_services = Arc::clone(&services);
        let download_env = environment.env.clone();
        let download_model = model;
        let download_result = Arc::clone(&result);
        let download_stop = Arc::clone(&stop);
        cx.background_executor()
            .spawn(async move {
                let outcome = download_services.download_model_for(&download_env, download_model);
                *download_result
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(outcome);
                download_stop.store(true, Ordering::Release);
            })
            .detach();

        let poll_services = Arc::clone(&services);
        let poll_env = environment.env.clone();
        let poll_model = model;
        let poll_latest = Arc::clone(&latest);
        let poll_stop = Arc::clone(&stop);
        let executor = cx.background_executor().clone();
        cx.background_executor()
            .spawn(async move {
                loop {
                    if poll_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let status = poll_services.model_status_for(&poll_env, poll_model);
                    *poll_latest
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(status);
                    executor.timer(Duration::from_millis(200)).await;
                }
            })
            .detach();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let latest = latest
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let outcome = result
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let done = outcome.is_some();
                let _ = this.update(cx, |this, cx| {
                    let mut refresh_after_error = false;
                    {
                        let card = &mut this.settings_ui.model_card;
                        if card.busy
                            && let Some(status) = latest
                        {
                            card.status = Some(status);
                            card.status_model = Some(model);
                        }
                        if let Some(outcome) = outcome {
                            card.busy = false;
                            match outcome {
                                Ok(status) => {
                                    card.status = Some(status);
                                    card.status_model = Some(model);
                                    card.error = None;
                                    card.status_loading = false;
                                }
                                Err(error) => {
                                    card.error = Some(error);
                                    refresh_after_error = true;
                                }
                            }
                        }
                    }
                    if refresh_after_error {
                        // A failed download can leave a stale or missing
                        // status; read it again off the foreground thread.
                        this.settings_refresh_model_status(cx);
                    }
                    cx.notify();
                });
                if done {
                    break;
                }
            }
        })
        .detach();
    }
}

// ---- rendering -------------------------------------------------------------

impl MainWindow {
    pub(super) fn render_settings_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.settings_sync_fields(window, cx);
        let active = self.settings_ui.section;
        if active == SettingsSection::Diagnostics
            && !self.settings_ui.doctor.started
            && !self.settings_ui.doctor.busy
        {
            self.settings_refresh_doctor(cx);
        }
        if active == SettingsSection::Dictation {
            let (engine, model) = {
                let settings = self.host.read(cx).settings();
                (settings.engine, settings.whisper_model)
            };
            let (engine_changed, model_changed, due) = {
                let card = &mut self.settings_ui.model_card;
                let changed = card.last_engine != Some(engine);
                let model_changed = card.last_model != Some(model);
                card.last_engine = Some(engine);
                card.last_model = Some(model);
                (
                    changed,
                    model_changed,
                    std::mem::take(&mut card.refresh_due),
                )
            };
            if model_changed {
                let card = &mut self.settings_ui.model_card;
                card.status = None;
                card.status_model = None;
                card.error = None;
                card.status_loading = false;
                card.status_generation = card.status_generation.wrapping_add(1);
            }
            let needs_status = self.settings_ui.model_card.status.is_none()
                || self.settings_ui.model_card.status_model != Some(model);
            if due
                || ((engine_changed || model_changed) && engine == Engine::Whisper)
                || needs_status
            {
                self.settings_refresh_model_status(cx);
            }
        }

        let nav = self.render_settings_nav(active, cx);
        let head = div()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px(px(shell::DETAIL_PADDING))
            .py_4()
            .border_b_1()
            .border_color(theme::hairline())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(theme::font_screen_title()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(active.label()),
                    )
                    .child(
                        div()
                            .mt_0p5()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_dim())
                            .child(active.hint()),
                    ),
            );

        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_w(px(shell::READING_WIDTH));
        if let Some(error) = self.settings_ui.refusal.clone() {
            content = content.child(div().mb_2().child(message_line(
                "settings-refusal".into(),
                error,
                palette::DANGER,
            )));
        }
        if let Some(error) = self.settings_ui.host_error.clone() {
            content = content.child(div().mb_2().child(message_line(
                "settings-host-error".into(),
                error,
                palette::DANGER,
            )));
        }
        if let Some(notice) = self.settings_ui.host_notice.clone() {
            content = content.child(div().mb_2().child(message_line(
                "settings-host-notice".into(),
                notice,
                theme::text_dim(),
            )));
        }
        let rows = self.settings_section_rows(active, window, cx);
        content = content.child(kit::rows(rows));

        let detail = shell::detail_pane().child(head).child(
            div()
                .id("scribe-settings-scroll")
                .debug_selector(|| "scribe-settings-scroll".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.settings_ui.scroll)
                .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, window, cx| {
                    scroll::consume_wheel(&this.settings_ui.scroll, event, window, cx);
                }))
                .p(px(shell::DETAIL_PADDING))
                .child(content),
        );

        shell::panes()
            .debug_selector(|| "scribe-settings-page".into())
            .child(nav)
            .child(detail)
            .into_any_element()
    }

    fn render_settings_nav(
        &mut self,
        active: SettingsSection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows = div().flex().flex_col();
        for section in SettingsSection::ALL {
            let selected = section == active;
            let selector = SharedString::from(format!("settings-section-{}", section.key()));
            let sel = format!("settings-section-{}", section.key());
            let focus = self.settings_ui.focus.get(section.focus_key()).cloned();
            let entity_key = cx.entity();
            let mut row = shell::list_row(selector, selected)
                .debug_selector(move || sel.clone())
                .role(gpui::Role::Tab)
                .aria_label(section.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_settings_section(section, cx);
                }))
                .on_key_down(move |event: &KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "enter" || event.keystroke.key == "space" {
                        entity_key.update(cx, |this, cx| {
                            this.select_settings_section(section, cx);
                        });
                        cx.stop_propagation();
                    }
                });
            if let Some(focus) = focus {
                row = row
                    .track_focus(&focus)
                    .focus(|style| style.border_1().border_color(palette::accent_ink()));
            }
            rows = rows.child(
                row.child(
                    div()
                        .text_size(px(theme::font_name()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(section.label()),
                )
                .child(
                    div()
                        .mt_0p5()
                        .text_size(px(theme::font_row_meta()))
                        .text_color(theme::text_dim())
                        .child(section.hint()),
                ),
            );
        }
        shell::list_pane(theme::scaled(176.))
            .child(
                div()
                    .flex_shrink_0()
                    .px_4()
                    .pt_3p5()
                    .pb_3()
                    .border_b_1()
                    .border_color(theme::hairline())
                    .text_size(px(theme::font_list_title()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child("Settings"),
            )
            .child(rows)
            .into_any_element()
    }

    fn settings_section_rows(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        match section {
            SettingsSection::General => self.settings_general_rows(window, cx),
            SettingsSection::Dictation => self.settings_dictation_rows(window, cx),
            SettingsSection::Injection => self.settings_injection_rows(window, cx),
            SettingsSection::History => self.settings_history_rows(window, cx),
            SettingsSection::Feedback => self.settings_feedback_rows(cx),
            SettingsSection::Diagnostics => self.settings_diagnostics_rows(cx),
        }
    }

    fn settings_switch_row(
        &mut self,
        key: &'static str,
        label: &'static str,
        desc: &'static str,
        first: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checked = setting_bool(self.host.read(cx).settings(), key);
        let id = SharedString::from(format!("settings-switch-{key}"));
        let selector = row_id(key);
        let entity = cx.entity();
        kit::switch_row_with_desc(
            id,
            label,
            selector,
            desc,
            checked,
            first,
            move |on, _window, cx| {
                entity.update(cx, |this, cx| {
                    this.settings_apply_bool(key, *on, cx);
                });
            },
        )
    }

    fn settings_text_row(
        &mut self,
        key: &'static str,
        label: &'static str,
        desc: &'static str,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entity) = self.settings_field_entity(key) else {
            return div().into_any_element();
        };
        let error = self.settings_ui.errors.get(key).cloned();
        let mut control = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(190.))
            .min_w_0()
            .child(field::text(
                SharedString::from(format!("settings-field-{key}")),
                &entity,
                window,
                cx,
            ));
        if let Some(error) = error {
            control = control.child(message_line(
                settings_error_selector(key),
                error,
                palette::DANGER,
            ));
        }
        kit::row_with_desc(row_id(key), label, desc, control, first)
    }

    fn settings_stack_text_row(
        &mut self,
        key: &'static str,
        label: &'static str,
        desc: &'static str,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entity) = self.settings_field_entity(key) else {
            return div().into_any_element();
        };
        let error = self.settings_ui.errors.get(key).cloned();
        let mut control = div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(desc),
            )
            .child(field::text(
                SharedString::from(format!("settings-field-{key}")),
                &entity,
                window,
                cx,
            ));
        if let Some(error) = error {
            control = control.child(message_line(
                settings_error_selector(key),
                error,
                palette::DANGER,
            ));
        }
        kit::stack_row(row_id(key), label, control, first)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the form helper carries the setting key, its visible copy, the \
                  segmented prefix/focus key, choices and row position; a struct \
                  would only move the positional list to the caller"
    )]
    fn settings_segmented_row(
        &mut self,
        key: &'static str,
        label: &'static str,
        desc: &'static str,
        prefix: &'static str,
        focus_key: &'static str,
        options: &'static [(&'static str, &'static str)],
        first: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = setting_string(self.host.read(cx).settings(), key);
        let choices = options
            .iter()
            .map(|(value, text)| kit::Choice::new(*value, *text, current == *value))
            .collect();
        let keys: Vec<&'static str> = options.iter().map(|(value, _)| *value).collect();
        let focus = self
            .settings_ui
            .focus
            .get(focus_key)
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let entity = cx.entity();
        let control =
            keyboard_segmented(prefix, choices, keys, &focus, move |picked, _window, cx| {
                entity.update(cx, |this, cx| {
                    this.settings_apply_choice(key, picked, cx);
                });
            });
        kit::row_with_desc(row_id(key), label, desc, control, first)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the panel helper mirrors the kit row's id, label, kind, enabled, \
                  focus and action; grouping them into a struct would only move \
                  the positional list to the caller"
    )]
    fn settings_action_button(
        &mut self,
        id: &'static str,
        label: impl Into<SharedString>,
        kind: warpui_kit_core::controls::BtnKind,
        enabled: bool,
        focus_key: &'static str,
        cx: &mut Context<Self>,
        on_activate: impl Fn(&mut MainWindow, &mut Context<MainWindow>) + 'static,
    ) -> AnyElement {
        let focus = self
            .settings_ui
            .focus
            .get(focus_key)
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let entity = cx.entity();
        keyboard_button(id, label, kind, enabled, &focus, move |_window, cx| {
            entity.update(cx, |this, cx| on_activate(this, cx));
        })
    }

    fn settings_key_status_text(&self) -> String {
        let mut text = if self.settings_ui.key_present {
            match &self.settings_ui.key_source {
                Some(source) => {
                    format!("Configured ({source}). Presence only; the key is never shown.")
                }
                None => "Configured. Presence only; the key is never shown.".to_string(),
            }
        } else {
            "No API key configured.".to_string()
        };
        if self
            .settings_ui
            .key_source
            .as_deref()
            .is_some_and(|line| line.contains("environment"))
        {
            text.push_str(
                " ELEVENLABS_API_KEY is set in the environment and takes precedence; it was not copied to the key file.",
            );
        }
        if !self.settings_ui.key_warnings.is_empty() {
            text.push(' ');
            text.push_str(&self.settings_ui.key_warnings.join(" "));
        }
        text
    }

    fn settings_general_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut first = true;
        macro_rules! push {
            ($row:expr) => {{
                rows.push($row);
                first = false;
            }};
        }
        #[cfg(windows)]
        let start_at_login_desc = WINDOWS_START_AT_LOGIN_DESC;
        #[cfg(not(windows))]
        let start_at_login_desc =
            "Write the FreeDesktop autostart entry (--background). Takes effect live.";
        push!(self.settings_switch_row(
            "start_at_login",
            "Start at login",
            start_at_login_desc,
            first,
            cx,
        ));
        push!(self.settings_switch_row(
            "close_to_tray",
            "Close to tray",
            "Closing the main window leaves the tray and core running. Off makes close take the explicit quit path.",
            first,
            cx,
        ));
        push!(self.settings_switch_row(
            "show_popup",
            "Show popup",
            "Show the live overlay while recording and for done/copied/no-speech/error cards.",
            first,
            cx,
        ));
        push!(self.settings_switch_row(
            "reduce_motion",
            "Reduce motion",
            "Skip overlay animation and snap the voice display to the latest real frame.",
            first,
            cx,
        ));
        push!(kit::row_with_desc(
            row_id("text_size"),
            "Text size",
            "Shared by every app in the suite; applied right away.",
            warpui_kit_core::text_size_control(),
            first,
        ));
        push!(kit::row_with_desc(
            row_id("palette"),
            "Palette",
            "Shared by every app in the suite; applied right away.",
            warpui_kit_core::palette_control(),
            first,
        ));

        rows.push(kit::subhead("API key"));
        let key_desc = self.settings_key_status_text();
        let busy = self.settings_ui.key_busy;
        let key_present = self.settings_ui.key_present;
        let verify_current = self.settings_action_button(
            "settings-verify-current-key",
            if busy {
                "Verifying…"
            } else {
                "Verify current key"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            key_present && !busy,
            "verify_current_key",
            cx,
            |this, cx| this.settings_start_verify_current_key(cx),
        );
        push!(kit::row_with_desc(
            row_id("api_key"),
            "API key",
            key_desc,
            verify_current,
            first,
        ));

        let key_input = self.settings_ui.key_input.clone();
        let key_error = self.settings_ui.key_error.clone();
        let key_notice = self.settings_ui.key_notice.clone();
        let key_verified = self.settings_ui.key_verified.clone();
        let key_busy = self.settings_ui.key_busy;
        let verify_save = self.settings_action_button(
            "settings-verify-save-key",
            if key_busy {
                "Verifying…"
            } else {
                "Verify & save"
            },
            warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
            !key_busy,
            "verify_save_key",
            cx,
            |this, cx| this.settings_start_verify_save_key(cx),
        );
        #[cfg(windows)]
        let key_help = WINDOWS_KEY_HELP;
        #[cfg(not(windows))]
        let key_help = "A new key is verified in memory with the free realtime handshake (no audio upload) before it is stored in the private key file. It is never displayed again.";
        let mut key_control = div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(key_help),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(field::text(
                        "settings-field-api_key",
                        &key_input,
                        window,
                        cx,
                    )))
                    .child(verify_save),
            );
        if let Some(error) = key_error {
            key_control = key_control.child(message_line(
                "settings-key-error".into(),
                error,
                palette::DANGER,
            ));
        }
        if let Some(notice) = key_notice {
            key_control = key_control.child(message_line(
                "settings-key-notice".into(),
                notice,
                palette::SUCCESS_BRIGHT,
            ));
        } else if key_verified.is_some() {
            key_control = key_control.child(message_line(
                "settings-key-verified".into(),
                "The current key has been verified.".to_string(),
                theme::text_dim(),
            ));
        }
        push!(kit::stack_row(
            row_id("replace_api_key"),
            "Replace API key",
            key_control,
            first,
        ));

        push!(self.settings_shortcut_row(first, cx));
        rows.push(kit::subhead("Setup and diagnostics"));
        let open_onboarding = self.settings_action_button(
            "settings-open-onboarding",
            "Open setup",
            warpui_kit_core::controls::BtnKind::Chip,
            true,
            "open_onboarding",
            cx,
            |this, cx| {
                this.host.update(cx, |host, cx| host.open_onboarding(cx));
            },
        );
        push!(kit::row_with_desc(
            row_id("onboarding"),
            "First-run setup",
            "Reopen the guided setup any time. Completing it once stops the first-run flow.",
            open_onboarding,
            first,
        ));
        let _ = first;
        rows
    }

    /// Selectable dictation shortcut: shows the current value, captures a new
    /// one on a focused key handler, and keeps the idle/validation/refusal
    /// path identical to every other Settings edit. Recording is deliberately
    /// not a text field: the stored string is canonical and the UI displays
    /// the friendly modifier/key names.
    fn settings_shortcut_row(&mut self, first: bool, cx: &mut Context<Self>) -> AnyElement {
        use warpui_kit_core::controls::BtnKind;

        let default = Shortcut::default();
        let (current, shortcut_error) = {
            let host = self.host.read(cx);
            (
                Shortcut::parse(&host.settings().shortcut).unwrap_or(default),
                host.shortcut_error().map(str::to_string),
            )
        };
        let capturing = self.settings_ui.shortcut_capturing;
        let error = self
            .settings_ui
            .shortcut_error
            .clone()
            .or_else(|| self.settings_ui.errors.get("shortcut").cloned());
        let capture_focus = self
            .settings_ui
            .focus
            .get("shortcut_capture")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let record_focus = self
            .settings_ui
            .focus
            .get("shortcut_record")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let reset_focus = self
            .settings_ui
            .focus
            .get("shortcut_reset")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());

        let record_entity = cx.entity();
        let capture_focus_for_click = capture_focus.clone();
        let record = keyboard_button(
            "settings-shortcut-record",
            if capturing {
                "Cancel"
            } else {
                "Record shortcut"
            },
            BtnKind::Chip,
            true,
            &record_focus,
            move |window, cx| {
                let start = !capturing;
                record_entity.update(cx, |this, cx| {
                    this.settings_ui.shortcut_capturing = start;
                    this.settings_ui.shortcut_error = None;
                    cx.notify();
                });
                if start {
                    window.focus(&capture_focus_for_click, cx);
                }
            },
        );

        let reset_entity = cx.entity();
        let reset = keyboard_button(
            "settings-shortcut-reset",
            format!("Reset to {}", default.display()),
            BtnKind::Chip,
            true,
            &reset_focus,
            move |_window, cx| {
                reset_entity.update(cx, |this, cx| {
                    this.settings_ui.shortcut_capturing = false;
                    this.settings_ui.shortcut_error = None;
                    this.settings_apply_value("shortcut", default.as_str(), cx);
                });
            },
        );

        let capture_entity = cx.entity();
        let capture = div()
            .id("settings-shortcut-capture")
            .debug_selector(|| "settings-shortcut-capture".into())
            .track_focus(&capture_focus)
            .rounded(px(6.))
            .border_1()
            .border_color(if capturing {
                palette::accent_ink()
            } else {
                theme::border_light()
            })
            .bg(theme::well())
            .px_2()
            .py_1()
            .min_w(px(220.))
            .text_size(px(theme::font_body()))
            .text_color(theme::text())
            .focus(|style| style.border_color(palette::accent_ink()))
            .on_key_down(move |event: &KeyDownEvent, _window, cx| {
                if !capture_entity.read(cx).settings_ui.shortcut_capturing {
                    return;
                }
                capture_entity.update(cx, |this, cx| {
                    this.settings_capture_shortcut(event, cx);
                });
                cx.stop_propagation();
            })
            .child(if capturing {
                "Press a shortcut… (Esc to cancel)".to_string()
            } else {
                current.display()
            });

        #[cfg(windows)]
        let shortcut_desc = "One global Windows hotkey: a function/navigation key (F9) or modifiers plus one key (Ctrl+Shift+Space). Press it once to start dictation and again to stop; Windows RegisterHotKey reports presses only, so hold-to-talk, Right Alt and AltGr are not used on Windows. Windows-key combinations are reserved. Applies when idle; a combination already reserved by Windows or another app shows an error here.";
        #[cfg(not(windows))]
        let shortcut_desc = "One global hold-to-talk shortcut: a function/navigation key (F9) or modifiers plus one key (Ctrl+Shift+Space). The generated Hyprland snippet is updated; reload Hyprland to apply it. Right Alt keeps its layout-aware, non-consuming path; other shortcuts consume their trigger key. A combination already grabbed by Hyprland cannot be captured here; choose a free one.";

        let mut control = div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(shortcut_desc),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(capture)
                    .child(record)
                    .child(reset),
            );
        if let Some(caution) = current.caution()
            && !capturing
        {
            control = control.child(message_line(
                "settings-shortcut-caution".into(),
                caution.to_string(),
                palette::WARN,
            ));
        }
        if let Some(error) = error {
            control = control.child(message_line(
                settings_error_selector("shortcut"),
                error,
                palette::DANGER,
            ));
        }
        if let Some(error) = shortcut_error {
            control = control.child(message_line(
                "settings-shortcut-registration-error".into(),
                error,
                palette::DANGER,
            ));
        }
        kit::stack_row(row_id("shortcut"), "Dictation shortcut", control, first)
    }

    fn settings_capture_shortcut(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.settings_ui.shortcut_capturing {
            return;
        }
        let modifiers = &event.keystroke.modifiers;
        if event.keystroke.key == "escape" && !modifiers.modified() {
            self.settings_ui.shortcut_capturing = false;
            self.settings_ui.shortcut_error = None;
            cx.notify();
            return;
        }
        match Shortcut::from_gpui_event(
            &event.keystroke.key,
            modifiers.control,
            modifiers.alt,
            modifiers.shift,
            modifiers.platform,
        ) {
            Ok(shortcut) => {
                self.settings_ui.shortcut_capturing = false;
                self.settings_ui.shortcut_error = None;
                self.settings_apply_value("shortcut", shortcut.as_str(), cx);
            }
            Err(error) => {
                self.settings_ui.shortcut_error = Some(error);
                cx.notify();
            }
        }
    }

    fn settings_dictation_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut first = true;
        macro_rules! push {
            ($row:expr) => {{
                rows.push($row);
                first = false;
            }};
        }
        let (engine, mode) = {
            let settings = self.host.read(cx).settings();
            (settings.engine, settings.dictation_mode)
        };
        push!(self.settings_segmented_row(
            "engine",
            "Dictation engine",
            ENGINE_ROW_DESC,
            "settings-engine",
            "segment:engine",
            &[
                ("elevenlabs", "ElevenLabs (cloud)"),
                ("whisper", "Whisper (local)"),
            ],
            first,
            cx,
        ));
        rows.push(
            div()
                .debug_selector(|| "settings-provider-note".into())
                .pb_2()
                .min_w_0()
                .whitespace_normal()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_dim())
                .child(PROVIDER_NOTE)
                .into_any_element(),
        );
        push!(self.settings_segmented_row(
            "dictation_mode",
            "Dictation mode",
            DICTATION_MODE_DESC,
            "settings-dictation_mode",
            "segment:dictation_mode",
            &[("live", "Live"), ("batch", "Batch")],
            first,
            cx,
        ));
        match engine {
            Engine::ElevenLabs => {
                if mode == DictationMode::Batch {
                    push!(
                        div()
                            .debug_selector(|| "settings-batch-note".into())
                            .pb_2()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_dim())
                            .child(CLOUD_BATCH_NOTE)
                            .into_any_element()
                    );
                }
                if !self.settings_ui.key_present {
                    push!(
                        div()
                            .pb_1()
                            .child(message_line(
                                SharedString::from("settings-missing-requirement"),
                                CLOUD_MISSING_KEY_HINT.to_string(),
                                palette::WARN,
                            ))
                            .into_any_element()
                    );
                }
                if mode == DictationMode::Live {
                    push!(self.settings_text_row(
                        "model",
                        "Model",
                        "Live model id (1–64 letters, digits, `.`, `_` or `-`). The fallback is automatic and is never a second provider.",
                        first,
                        window,
                        cx,
                    ));
                }
                push!(self.settings_text_row(
                    "language",
                    "ElevenLabs language",
                    "`auto` lets Scribe detect the language, or use a 2–3 letter code such as `tr`. This is separate from the Whisper language.",
                    first,
                    window,
                    cx,
                ));
                if mode == DictationMode::Batch {
                    push!(self.settings_switch_row(
                        "batch_no_verbatim",
                        "Remove filler words",
                        "On by default. Ask Scribe batch to drop filler words, repetitions and false starts from the transcript (no_verbatim).",
                        first,
                        cx,
                    ));
                    push!(self.settings_segmented_row(
                        "batch_numbers_format",
                        "Numbers format",
                        "How Scribe batch writes numbers: digits (the default) or words. Scribe v3 only; the scribe_v2 fallback ignores it.",
                        "settings-batch_numbers_format",
                        "segment:batch_numbers_format",
                        &[("digits", "Digits"), ("words", "Words")],
                        first,
                        cx,
                    ));
                    push!(self.settings_switch_row(
                        "batch_tag_audio_events",
                        "Tag audio events",
                        "Off by default. Ask Scribe batch to tag non-speech audio events such as [laughter] or [music] in the transcript (tag_audio_events).",
                        first,
                        cx,
                    ));
                    push!(self.settings_stack_text_row(
                        "keyterms",
                        "Keyterms",
                        "Comma-separated names, products or jargon. Up to 100 terms, 50 characters each and 1000 characters total. A non-empty list incurs the API's keyterm surcharge while it applies.",
                        first,
                        window,
                        cx,
                    ));
                    push!(self.settings_switch_row(
                        "fallback_to_local",
                        "Fallback to local",
                        FALLBACK_TO_LOCAL_DESC,
                        first,
                        cx,
                    ));
                    push!(self.settings_text_row(
                        "max_session_secs",
                        "Max session (seconds)",
                        "Positive integer. Stop recording at this limit even if the hold key was not released; the take is still transcribed.",
                        first,
                        window,
                        cx,
                    ));
                } else {
                    push!(self.settings_segmented_row(
                        "commit",
                        "Commit strategy",
                        "turn_prediction lets Scribe v3 Live decide when a turn ends; vad uses the silence threshold; manual still commits when the take stops.",
                        "settings-commit",
                        "segment:commit",
                        &[
                            ("turn_prediction", "Turn prediction"),
                            ("vad", "VAD"),
                            ("manual", "Manual"),
                        ],
                        first,
                        cx,
                    ));
                    push!(self.settings_text_row(
                        "vad_silence_threshold_secs",
                        "VAD silence (seconds)",
                        "0.192–3.0. Silence at which the server commits a segment when turn prediction has not.",
                        first,
                        window,
                        cx,
                    ));
                    push!(self.settings_stack_text_row(
                        "keyterms",
                        "Keyterms",
                        "Comma-separated names, products or jargon. Up to 100 terms, 50 characters each and 1000 characters total. Applying keyterms during a take is sent live; a non-empty list incurs the API's keyterm surcharge while it applies.",
                        first,
                        window,
                        cx,
                    ));
                    push!(self.settings_stack_text_row(
                        "secondary_languages",
                        "Secondary languages",
                        "Comma-separated 2–3 letter codes (up to 10, duplicates dropped) that narrow detection around the main language. Not a translation feature.",
                        first,
                        window,
                        cx,
                    ));
                    push!(self.settings_switch_row(
                        "filter_background_audio",
                        "Filter background audio",
                        "Ask the server's voice-activity detector to ignore nearby conversations. Scribe v3 Live only; omitted on the fallback model.",
                        first,
                        cx,
                    ));
                    push!(self.settings_switch_row(
                        "multilang_mode",
                        "Multilang mode",
                        "Follow speakers who switch language mid-sentence, each in its own script. Scribe v3 Live only; omitted on the fallback model.",
                        first,
                        cx,
                    ));
                    push!(self.settings_text_row(
                        "keepalive_interval_ms",
                        "Keepalive interval (ms)",
                        "0 (off) or 500–10000. Scribe v3 Live only; useful behind proxies that close idle sockets.",
                        first,
                        window,
                        cx,
                    ));
                    push!(self.settings_switch_row(
                        "reconnect_context",
                        "Reconnect context",
                        "When the realtime socket drops mid-take, reconnect and send the last 50 characters already shown so the sentence continues (audio up to two seconds is replayed).",
                        first,
                        cx,
                    ));
                    push!(self.settings_switch_row(
                        "fallback_to_local",
                        "Fallback to local",
                        FALLBACK_TO_LOCAL_DESC,
                        first,
                        cx,
                    ));
                    push!(self.settings_text_row(
                        "max_session_secs",
                        "Max session (seconds)",
                        "Positive integer. Stop recording at this limit even if the hold key was not released; the take is still transcribed.",
                        first,
                        window,
                        cx,
                    ));
                }
            }
            Engine::Whisper => {
                let selected_model = self.host.read(cx).settings().whisper_model;
                push!(self.settings_segmented_row(
                    "whisper_model",
                    "Whisper model",
                    WHISPER_MODEL_DESC,
                    "settings-whisper_model",
                    "segment:whisper_model",
                    WHISPER_MODEL_CHOICES,
                    first,
                    cx,
                ));
                let status = if self.settings_ui.model_card.status_model == Some(selected_model) {
                    self.settings_ui.model_card.status.clone()
                } else {
                    None
                };
                let error = self.settings_ui.model_card.error.clone();
                let (show_download, download_enabled, download_label) =
                    self.settings_model_download_view();
                let status_text = match &status {
                    Some(status) => status.summary_line_for(selected_model),
                    None => format!("Checking {} model status…", selected_model.display_name()),
                };
                let mut card_control = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_dim())
                            .child(MODEL_CARD_DESC),
                    )
                    .child(
                        div()
                            .debug_selector(|| "settings-model-status".into())
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text())
                            .child(status_text),
                    );
                if let Some(error) = error {
                    card_control = card_control.child(message_line(
                        SharedString::from("settings-model-error"),
                        format!("Model download failed: {error}"),
                        palette::DANGER,
                    ));
                }
                if show_download {
                    let download = self.settings_action_button(
                        "settings-model-download",
                        download_label,
                        warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
                        download_enabled,
                        "model_download",
                        cx,
                        |this, cx| this.settings_start_model_download(cx),
                    );
                    card_control = card_control.child(div().flex().child(download));
                }
                let card = div()
                    .debug_selector(|| "settings-model-card".into())
                    .child(kit::stack_row(
                        row_id("model_card"),
                        format!("{} model", selected_model.display_name()),
                        card_control,
                        first,
                    ))
                    .into_any_element();
                push!(card);
                if let Some(status) = &status
                    && !status.is_ready()
                {
                    let hint = match status {
                        ModelStatusView::Missing => LOCAL_MODEL_MISSING_HINT,
                        ModelStatusView::Downloading { .. } => LOCAL_MODEL_DOWNLOADING_HINT,
                        ModelStatusView::Invalid { .. } => LOCAL_MODEL_INVALID_HINT,
                        ModelStatusView::Ready { .. } => "",
                    };
                    if !hint.is_empty() {
                        push!(
                            div()
                                .pb_1()
                                .child(message_line(
                                    SharedString::from("settings-missing-requirement"),
                                    hint.to_string(),
                                    palette::WARN,
                                ))
                                .into_any_element()
                        );
                    }
                }
                if mode == DictationMode::Batch {
                    push!(
                        div()
                            .debug_selector(|| "settings-batch-local-note".into())
                            .pb_2()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_dim())
                            .child(WHISPER_BATCH_NOTE)
                            .into_any_element()
                    );
                }
                push!(self.settings_text_row(
                    "whisper_threads",
                    "Inference threads",
                    WHISPER_THREADS_DESC,
                    first,
                    window,
                    cx,
                ));
                push!(self.settings_text_row(
                    "whisper_beam",
                    "Final beam size",
                    WHISPER_BEAM_DESC,
                    first,
                    window,
                    cx,
                ));
                push!(self.settings_switch_row(
                    "whisper_adaptive_audio_ctx",
                    "Adapt encoder to audio length",
                    WHISPER_ADAPTIVE_AUDIO_CTX_DESC,
                    first,
                    cx,
                ));
                let device_desc = if VULKAN_AVAILABLE {
                    WHISPER_DEVICE_DESC
                } else {
                    WHISPER_DEVICE_UNAVAILABLE_DESC
                };
                push!(self.settings_segmented_row(
                    "whisper_device",
                    "Inference device",
                    device_desc,
                    "settings-whisper_device",
                    "segment:whisper_device",
                    WHISPER_DEVICE_CHOICES,
                    first,
                    cx,
                ));
                rows.push(
                    div()
                        .debug_selector(|| "settings-whisper-power-note".into())
                        .pb_2()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(WHISPER_POWER_NOTE)
                        .into_any_element(),
                );
                push!(self.settings_text_row(
                    "whisper_language",
                    "Whisper language",
                    WHISPER_LANGUAGE_DESC,
                    first,
                    window,
                    cx,
                ));
                push!(self.settings_stack_text_row(
                    "keyterms",
                    "Keyterms",
                    WHISPER_KEYTERMS_DESC,
                    first,
                    window,
                    cx,
                ));
                push!(self.settings_text_row(
                    "max_session_secs",
                    "Max session (seconds)",
                    "Positive integer. Stop recording at this limit even if the hold key was not released; the take is still transcribed.",
                    first,
                    window,
                    cx,
                ));
            }
        }
        let _ = first;
        rows
    }

    fn settings_injection_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut first = true;
        macro_rules! push {
            ($row:expr) => {{
                rows.push($row);
                first = false;
            }};
        }
        let (batch, inject_mode) = {
            let settings = self.host.read(cx).settings();
            (
                settings.dictation_mode == DictationMode::Batch,
                settings.inject,
            )
        };
        let clipboard_mode = inject_mode == InjectMode::Clipboard;
        let overlay_mode = inject_mode == InjectMode::Overlay;
        #[cfg(windows)]
        let inject_mode_desc = if batch {
            WINDOWS_BATCH_INJECT_MODE_DESC
        } else {
            WINDOWS_INJECT_MODE_DESC
        };
        #[cfg(not(windows))]
        let inject_mode_desc = if batch {
            BATCH_INJECT_MODE_DESC
        } else {
            "How text reaches the focused app. Auto inserts live through the token-checked fcitx5 addon and copies when no context is available; live never pastes; deferred inserts once at stop when the target token is still current; clipboard records the take and copies the finished transcript once at stop without inserting; overlay does the same copy and shows the transcript on the interactive overlay with Copy and New dictation actions, collapsing to a microphone after the configured timeout. The microphone is visible at startup whenever overlay is selected and returns whenever the overlay is idle. In overlay mode an X on the active dictation card cancels the take without transcribing or copying; on a local Whisper Transcribing card it cancels the finalisation and returns to the microphone."
        };
        #[cfg(windows)]
        let live_preedit_desc = WINDOWS_LIVE_PREEDIT_DESC;
        #[cfg(not(windows))]
        let live_preedit_desc = "Show the volatile partial transcript as underlined fcitx5 preedit while speaking. Off still commits final segments live.";
        #[cfg(windows)]
        let commit_timeout_desc = WINDOWS_COMMIT_TIMEOUT_DESC;
        #[cfg(not(windows))]
        let commit_timeout_desc = "100–5000. How long one fcitx5 addon D-Bus call may take before it is reported as commit_failed.";
        #[cfg(windows)]
        let clipboard_desc = WINDOWS_CLIPBOARD_DESC;
        #[cfg(not(windows))]
        let clipboard_desc = "keep leaves the transcript on the clipboard. restore is inert under the approved T06 Option A clipboard-only route: no paste or restore is attempted.";
        push!(self.settings_segmented_row(
            "inject",
            "Injection mode",
            inject_mode_desc,
            "settings-inject",
            "segment:inject",
            &[
                ("auto", "Auto"),
                ("live", "Live"),
                ("deferred", "Deferred"),
                ("clipboard", "Clipboard"),
                ("overlay", "Overlay"),
            ],
            first,
            cx,
        ));
        if batch {
            rows.push(
                div()
                    .debug_selector(|| "settings-batch-inject-note".into())
                    .pb_2()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(BATCH_INJECT_NOTE)
                    .into_any_element(),
            );
        }
        if clipboard_mode {
            rows.push(
                div()
                    .debug_selector(|| "settings-clipboard-inject-note".into())
                    .pb_2()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(CLIPBOARD_INJECT_NOTE)
                    .into_any_element(),
            );
        }
        if overlay_mode {
            rows.push(
                div()
                    .debug_selector(|| "settings-overlay-inject-note".into())
                    .pb_2()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(OVERLAY_INJECT_NOTE)
                    .into_any_element(),
            );
            push!(self.settings_text_row(
                "overlay_collapse_secs",
                "Overlay collapse (s)",
                OVERLAY_COLLAPSE_DESC,
                first,
                window,
                cx,
            ));
        }
        if !batch && !clipboard_mode && !overlay_mode {
            push!(self.settings_switch_row(
                "live_preedit",
                "Live preedit",
                live_preedit_desc,
                first,
                cx,
            ));
            push!(self.settings_switch_row(
                "hold_live",
                "Hold live",
                "Allow live typing for the push-to-talk start/stop pair. Off records and inserts at stop; toggle stays live-capable.",
                first,
                cx,
            ));
        }
        push!(self.settings_text_row(
            "commit_timeout_ms",
            "Commit timeout (ms)",
            commit_timeout_desc,
            first,
            window,
            cx,
        ));
        rows.push(
            div()
                .debug_selector(|| "settings-clipboard-note".into())
                .pt_2()
                .min_w_0()
                .whitespace_normal()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_dim())
                .child(CLIPBOARD_NOTE)
                .into_any_element(),
        );
        push!(self.settings_segmented_row(
            "clipboard",
            "Clipboard policy",
            clipboard_desc,
            "settings-clipboard",
            "segment:clipboard",
            &[("keep", "Keep"), ("restore", "Restore")],
            first,
            cx,
        ));
        push!(self.settings_text_row(
            "paste_settle_ms",
            "Paste settle (ms)",
            PASTE_SETTLE_DESC,
            first,
            window,
            cx,
        ));
        let _ = first;
        rows
    }

    fn settings_history_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut first = true;
        macro_rules! push {
            ($row:expr) => {{
                rows.push($row);
                first = false;
            }};
        }
        push!(self.settings_switch_row(
            "history",
            "History",
            "Append each finished dictation to history.json (text + metadata only, never audio paths). Off stops new writes and leaves the file alone; clearing is separate.",
            first,
            cx,
        ));
        push!(self.settings_text_row(
            "history_retention_days",
            "Retention days",
            "1–3650. Entries older than this are dropped when history is written.",
            first,
            window,
            cx,
        ));
        push!(self.settings_text_row(
            "history_retention_entries",
            "Retention entries",
            "1–100000. Maximum entries kept, newest first.",
            first,
            window,
            cx,
        ));
        let open_history = self.settings_action_button(
            "settings-open-history",
            "Open History",
            warpui_kit_core::controls::BtnKind::Chip,
            true,
            "open_history",
            cx,
            |this, cx| {
                this.host
                    .update(cx, |host, cx| host.set_section(MainSection::History, cx));
            },
        );
        push!(kit::row_with_desc(
            row_id("history_clear_link"),
            "Clear history",
            "History clearing lives on the History page and asks once with the exact entry count. Clearing is separate from turning new writes off.",
            open_history,
            first,
        ));
        let _ = first;
        rows
    }

    fn settings_feedback_rows(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut first = true;
        macro_rules! push {
            ($row:expr) => {{
                rows.push($row);
                first = false;
            }};
        }
        #[cfg(windows)]
        let tones_desc = WINDOWS_TONES_DESC;
        #[cfg(not(windows))]
        let tones_desc =
            "Play the generated start/stop/error cues. A missing pw-play is non-fatal.";
        #[cfg(windows)]
        let pause_media_desc = WINDOWS_PAUSE_MEDIA_DESC;
        #[cfg(not(windows))]
        let pause_media_desc = "Pause playing MPRIS media while a dictation runs and give it back afterwards; players that cannot pause are muted. Off disables pausing; a leftover crash ticket is still recovered on start.";
        #[cfg(windows)]
        let held_players_desc = WINDOWS_HELD_PLAYERS_DESC;
        #[cfg(not(windows))]
        let held_players_desc = "Players currently held by the media pause ticket (identity and mode only; device volume is never exposed). State updates after a take and after Resume.";
        push!(self.settings_switch_row("tones", "Tones", tones_desc, first, cx,));
        push!(self.settings_switch_row("pause_media", "Pause media", pause_media_desc, first, cx,));

        let held = self.host.read(cx).held_players().to_vec();
        let has_held = !held.is_empty();
        let resume = self.settings_action_button(
            "feedback-resume",
            "Resume media",
            warpui_kit_core::controls::BtnKind::Chip,
            has_held,
            "resume_media",
            cx,
            |this, cx| {
                this.host.update(cx, |host, _| {
                    host.resume_media();
                });
            },
        );
        let mut list = div().flex().flex_col().gap_1().w_full().min_w_0();
        if held.is_empty() {
            list = list.child(
                div()
                    .debug_selector(|| "feedback-nothing-held".into())
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text_dim())
                    .child("Nothing held."),
            );
        } else {
            for (index, player) in held.iter().enumerate() {
                let sel = format!("feedback-held-{index}");
                let selector = SharedString::from(sel.clone());
                list = list.child(
                    div()
                        .id(selector)
                        .debug_selector(move || sel.clone())
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(px(theme::font_body()))
                                .text_color(theme::text())
                                .child(player.identity.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .rounded(px(4.))
                                .px_1p5()
                                .bg(theme::raised())
                                .text_size(px(theme::font_meta()))
                                .text_color(theme::text_dim())
                                .child(if player.mode.trim().is_empty() {
                                    "held".to_string()
                                } else {
                                    player.mode.clone()
                                }),
                        ),
                );
            }
        }
        let control = div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(held_players_desc),
            )
            .child(list)
            .child(div().flex().child(resume));
        push!(kit::stack_row(
            row_id("held_players"),
            "Held media players",
            control,
            first,
        ));
        let _ = first;
        rows
    }

    fn settings_diagnostics_rows(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut first = true;
        macro_rules! push {
            ($row:expr) => {{
                rows.push($row);
                first = false;
            }};
        }

        let doctor_busy = self.settings_ui.doctor.busy;
        let refresh_doctor = self.settings_action_button(
            "settings-doctor-refresh",
            if doctor_busy {
                "Running…"
            } else {
                "Refresh diagnostics"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !doctor_busy,
            "doctor_refresh",
            cx,
            |this, cx| this.settings_refresh_doctor(cx),
        );
        let mut doctor_control = div().flex().flex_col().gap_2().w_full().min_w_0().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(refresh_doctor),
        );
        if let Some(error) = self.settings_ui.doctor.error.clone() {
            doctor_control = doctor_control.child(message_line(
                "settings-doctor-error".into(),
                error,
                palette::DANGER,
            ));
        }
        if let Some(report) = self.settings_ui.doctor.report.clone() {
            doctor_control = doctor_control.child(message_line(
                "settings-doctor-summary".into(),
                doctor_summary(&report),
                if report.failed() {
                    palette::DANGER
                } else {
                    theme::text_dim()
                },
            ));
            doctor_control = doctor_control.child(render_doctor_checks(&report, "settings-doctor"));
        }
        push!(kit::stack_row(
            row_id("doctor"),
            "Diagnostics",
            doctor_control,
            first,
        ));

        let _ = first;
        rows
    }
}

// ---- probe accessors (read-only) -------------------------------------------

impl MainWindow {
    /// Focus handle for one settings text field, so a headless probe can type
    /// into it through the real input path. `"api_key"` names the key field.
    #[doc(hidden)]
    pub fn settings_field_focus(&self, key: &str, cx: &App) -> Option<FocusHandle> {
        self.settings_field_entity(key)
            .map(|entity| entity.read(cx).focus_handle(cx))
    }

    /// Current text of one settings text field (for round-trip probes). The
    /// value is read from the input state only; nothing logs or renders it.
    #[doc(hidden)]
    pub fn settings_field_value(&self, key: &str, cx: &App) -> Option<String> {
        self.settings_field_entity(key)
            .map(|entity| entity.read(cx).value().to_string())
    }

    #[doc(hidden)]
    pub fn settings_action_focus(&self, key: &str) -> Option<FocusHandle> {
        self.settings_ui.focus.get(key).cloned()
    }

    #[doc(hidden)]
    pub fn settings_error_text(&self, key: &str) -> Option<String> {
        self.settings_ui.errors.get(key).cloned()
    }

    #[doc(hidden)]
    pub fn settings_refusal_text(&self) -> Option<String> {
        self.settings_ui.refusal.clone()
    }

    #[doc(hidden)]
    pub fn settings_host_error_text(&self) -> Option<String> {
        self.settings_ui.host_error.clone()
    }

    #[doc(hidden)]
    pub fn settings_host_notice_text(&self) -> Option<String> {
        self.settings_ui.host_notice.clone()
    }

    /// `(present, source_line, notice, error, busy)`: presence and safe
    /// sentences only, never a key value.
    #[doc(hidden)]
    pub fn settings_key_state(
        &self,
    ) -> (bool, Option<String>, Option<String>, Option<String>, bool) {
        (
            self.settings_ui.key_present,
            self.settings_ui.key_source.clone(),
            self.settings_ui.key_notice.clone(),
            self.settings_ui.key_error.clone(),
            self.settings_ui.key_busy,
        )
    }

    #[doc(hidden)]
    pub fn settings_key_input_masked(&self, cx: &App) -> bool {
        self.settings_ui
            .key_input
            .read(cx)
            .presentation()
            .is_masked()
    }

    #[doc(hidden)]
    pub fn settings_section_key(&self) -> &'static str {
        self.settings_ui.section.key()
    }

    #[doc(hidden)]
    pub fn settings_shortcut_display(&self, cx: &App) -> String {
        Shortcut::parse(&self.host.read(cx).settings().shortcut)
            .unwrap_or_default()
            .display()
    }

    #[doc(hidden)]
    pub fn settings_doctor_report(&self) -> Option<Report> {
        self.settings_ui.doctor.report.clone()
    }

    /// `(status, busy, error)`: the model card state seeded through
    /// `PanelServices::model_status` / `download_model`. Safe sentences only;
    /// the UI never reads the filesystem itself.
    #[doc(hidden)]
    pub fn settings_model_card_state(&self) -> (Option<ModelStatusView>, bool, Option<String>) {
        (
            self.settings_ui.model_card.status.clone(),
            self.settings_ui.model_card.busy,
            self.settings_ui.model_card.error.clone(),
        )
    }

    /// `(shown, enabled, label)` for the model card's Download action.
    #[doc(hidden)]
    pub fn settings_model_download_control(&self) -> (bool, bool, &'static str) {
        self.settings_model_download_view()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_injection_labels_are_honest_and_inert_where_required() {
        assert!(CLIPBOARD_NOTE.contains("Unicode SendInput"));
        assert!(CLIPBOARD_NOTE.contains("uncommitted remainder"));
        assert!(CLIPBOARD_NOTE.contains("clipboard once"));
        assert!(CLIPBOARD_NOTE.contains("never sends a synthetic paste chord"));
        assert!(CLIPBOARD_NOTE.contains("clipboard = restore"));
        assert!(CLIPBOARD_NOTE.contains("inert"));
        assert!(CLIPBOARD_NOTE.contains("never restore or paste"));
        assert!(PASTE_SETTLE_DESC.contains("Inert on Windows"));
        assert!(PASTE_SETTLE_DESC.contains("no synthetic paste"));
        assert!(PASTE_SETTLE_DESC.contains("remainder once"));

        assert!(WINDOWS_INJECT_MODE_DESC.contains("Unicode SendInput"));
        assert!(WINDOWS_INJECT_MODE_DESC.contains("original target window"));
        assert!(WINDOWS_INJECT_MODE_DESC.contains("uncommitted remainder once"));
        assert!(WINDOWS_INJECT_MODE_DESC.contains("Clipboard records"));
        assert!(WINDOWS_INJECT_MODE_DESC.contains("without calling SendInput"));
        assert!(WINDOWS_INJECT_MODE_DESC.contains("no mode pastes or restores"));
        assert!(WINDOWS_BATCH_INJECT_MODE_DESC.contains("Clipboard and Overlay copy"));
        assert!(WINDOWS_BATCH_INJECT_MODE_DESC.contains("without calling SendInput"));
        assert!(WINDOWS_INJECT_MODE_DESC.contains("Overlay does the same copy"));
        assert!(OVERLAY_INJECT_NOTE.contains("auto-copies"));
        assert!(OVERLAY_COLLAPSE_DESC.contains("microphone"));
        assert!(WINDOWS_LIVE_PREEDIT_DESC.contains("Unsupported and inert"));
        assert!(WINDOWS_LIVE_PREEDIT_DESC.contains("overlay only"));
        assert!(WINDOWS_LIVE_PREEDIT_DESC.contains("never as in-target preedit"));
        assert!(WINDOWS_LIVE_PREEDIT_DESC.contains("still type live"));
        assert!(WINDOWS_CLIPBOARD_DESC.contains("restore is inert on Windows"));
        assert!(WINDOWS_CLIPBOARD_DESC.contains("no paste or restore is attempted"));
        assert!(WINDOWS_CLIPBOARD_DESC.contains("stays on the clipboard"));
        assert!(WINDOWS_COMMIT_TIMEOUT_DESC.contains("does not change insertion timing"));
    }

    #[test]
    fn windows_settings_copy_has_no_linux_remediation_or_routes() {
        let copy = [
            CLIPBOARD_NOTE,
            PASTE_SETTLE_DESC,
            WINDOWS_START_AT_LOGIN_DESC,
            WINDOWS_KEY_HELP,
            WINDOWS_INJECT_MODE_DESC,
            WINDOWS_LIVE_PREEDIT_DESC,
            WINDOWS_COMMIT_TIMEOUT_DESC,
            WINDOWS_CLIPBOARD_DESC,
            WINDOWS_TONES_DESC,
            WINDOWS_PAUSE_MEDIA_DESC,
            WINDOWS_HELD_PLAYERS_DESC,
        ]
        .join("\n")
        .to_ascii_lowercase();
        for linux_only in [
            "fcitx",
            "hyprland",
            "hypr",
            "wayland",
            "systemd",
            "d-bus",
            "dbus",
            "mpris",
            "pw-play",
            "wl-copy",
            "freedesktop",
            "xdg",
            "token-checked",
            "underlined fcitx",
        ] {
            assert!(
                !copy.contains(linux_only),
                "Windows settings copy still mentions {linux_only}"
            );
        }
    }

    #[test]
    fn windows_general_and_feedback_copy_matches_the_platform() {
        assert!(WINDOWS_START_AT_LOGIN_DESC.contains("Windows"));
        assert!(WINDOWS_START_AT_LOGIN_DESC.contains("--background"));
        assert!(WINDOWS_START_AT_LOGIN_DESC.contains("current executable"));
        assert!(WINDOWS_START_AT_LOGIN_DESC.contains("removes the per-user startup entry"));
        assert!(WINDOWS_KEY_HELP.contains("DPAPI"));
        assert!(WINDOWS_KEY_HELP.contains("no audio upload"));
        assert!(WINDOWS_TONES_DESC.contains("Windows audio output"));
        assert!(WINDOWS_TONES_DESC.contains("non-fatal"));
        assert!(WINDOWS_PAUSE_MEDIA_DESC.contains("Best-effort"));
        assert!(
            WINDOWS_PAUSE_MEDIA_DESC.contains("Unsupported or unavailable players are left alone")
        );
        assert!(WINDOWS_PAUSE_MEDIA_DESC.contains("device volume is never changed"));
        assert!(WINDOWS_HELD_PLAYERS_DESC.contains("device volume is never exposed"));
    }
}
