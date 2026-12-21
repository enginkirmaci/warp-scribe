//! First-run onboarding (T32/T43.4): welcome and cost/privacy disclosure, API
//! key entry or env key, platform readiness, diagnostics, autostart and the
//! ready/not-ready state.
//!
//! Linux keeps the fcitx5 addon status/install (never restarting the service)
//! and the generated Right Alt snippet with its owner-owned load line. Windows
//! presents the native platform flow instead: API key, best-effort microphone
//! guidance/readiness via [`crate::panel::PanelServices::platform_readiness`],
//! built-in Right Alt and SendInput/clipboard guidance, diagnostics and the
//! per-user background startup toggle. Finish on Windows requires only the key
//! and native platform readiness; there is no addon or generated snippet.
//!
//! The flow is a page in the main window, not a modal: it never blocks the
//! tray, quit or the close-to-tray path. A fresh HOME (no onboarding marker)
//! starts here; completing setup once writes `~/.warp/scribe/onboarding.json`
//! and never shows the flow at launch again. Skipping/dismissing leaves the
//! marker absent and History/ Settings show a visible route back.
//!
//! All network/key verification, doctor and addon work runs through the
//! `PanelServices` seam off the GPUI foreground thread. The generated snippet
//! comes from the core snippet module and is written only under
//! `~/.warp/scribe/hyprland/`; the app never edits `~/.config/hypr` or restarts
//! fcitx5.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, FontWeight, IntoElement,
    ScrollHandle, SharedString, Window, div, px,
};
use gpui_kit::component::input::{InputEvent, InputState};
use warp_scribe_core::doctor::Report;
use warp_scribe_core::key;
use warp_scribe_core::settings::Engine;
#[cfg(not(windows))]
use warp_scribe_core::shortcut::parse_or_default;
use warp_scribe_core::snippet::WriteOutcome;
#[cfg(not(windows))]
use warp_scribe_core::snippet::{self, HYPRLAND_LOAD_LINE};
use warpui_kit_core::palette;
use warpui_kit_core::settings as kit;
use warpui_kit_core::{field, scroll, shell};

use super::settings::{DoctorUi, doctor_summary, render_doctor_checks, spawn_polled};
use super::widgets::{keyboard_button, keyboard_segmented};
use super::window::MainWindow;
use crate::host::{Host, MainSection};
#[cfg(not(windows))]
use crate::panel::AddonInstallView;
#[cfg(windows)]
use crate::panel::PlatformReadinessView;
use crate::panel::{AddonStatusView, KeyJobOutcome, ModelStatusView, run_key_job};
use crate::theme;

/// Engine choice labels on the overview card, matching Settings and the app's
/// English UI.
const ENGINE_CLOUD_LABEL: &str = "Cloud (ElevenLabs)";
const ENGINE_LOCAL_LABEL: &str = "Local (Whisper)";

/// Local-engine privacy and cost disclosure. Dictation audio never leaves the
/// machine; the pinned model download is the only network action, and only the
/// user starts it.
const LOCAL_PRIVACY_COST: &str = "Local dictation: audio stays on this device and is never sent to the network for dictation; no API key is needed; no cloud credits are used. The only network action is the explicit model download from Hugging Face of the pinned whisper.cpp ggml-medium-q8_0.bin; dictation itself stays offline.";
const LOCAL_PRIVACY_STORAGE: &str = "History stores text and metadata locally and never audio paths. Successful and empty takes delete their temporary WAV; failed takes stay in a private local spool for retry. Warp Scribe keeps its own history and recordings.";

/// Addon setup state: read-only status, install progress and safe sentences.
#[derive(Default)]
pub struct AddonUi {
    pub status: Option<AddonStatusView>,
    pub error: Option<String>,
    pub checking: bool,
    pub checking_started: bool,
    pub installing: bool,
    pub notice: Option<String>,
    pub install_notes: Vec<String>,
}

/// Generated Right Alt snippet state.
#[derive(Default)]
pub struct SnippetUi {
    pub outcome: Option<WriteOutcome>,
    pub path: Option<PathBuf>,
    pub cli_path: Option<PathBuf>,
    pub error: Option<String>,
    pub busy: bool,
    pub generated: bool,
}

/// Local Whisper Medium model state: the last status read, download progress
/// polling and a safe error sentence.
#[derive(Default)]
pub struct ModelUi {
    pub status: Option<ModelStatusView>,
    pub checking: bool,
    pub downloading: bool,
    pub error: Option<String>,
}

/// Windows-only setup state: best-effort native platform/capture readiness.
#[cfg(windows)]
#[derive(Default)]
pub struct PlatformUi {
    pub readiness: Option<PlatformReadinessView>,
    pub busy: bool,
    pub error: Option<String>,
}

/// The app-owned state of the first-run/setup page.
pub struct OnboardingUi {
    pub scroll: ScrollHandle,
    pub focus: BTreeMap<&'static str, FocusHandle>,
    pub key_input: Entity<InputState>,
    pub loaded: bool,
    pub load_started: bool,
    pub loading: bool,
    pub load_error: Option<String>,
    pub engine: Engine,
    pub engine_pending: Option<Engine>,
    pub page_shown: bool,
    pub key_present: bool,
    pub key_source: Option<String>,
    pub key_warnings: Vec<String>,
    pub key_busy: bool,
    pub key_verified: Option<String>,
    pub key_error: Option<String>,
    pub key_notice: Option<String>,
    pub key_clear_pending: bool,
    pub model: ModelUi,
    pub addon: AddonUi,
    pub snippet: SnippetUi,
    #[cfg(windows)]
    pub platform: PlatformUi,
    pub doctor: DoctorUi,
    pub action_error: Option<String>,
}

/// The result of the one background onboarding load. It carries presence and
/// safe sentences only: the loaded key value is dropped inside the job.
struct KeyInfo {
    present: bool,
    source: Option<String>,
    warnings: Vec<String>,
}

struct OnboardingLoad {
    key: KeyInfo,
    model: ModelStatusView,
    #[cfg(not(windows))]
    addon: Result<AddonStatusView, String>,
    doctor: Report,
    #[cfg(not(windows))]
    snippet: Result<(WriteOutcome, PathBuf, PathBuf), String>,
    #[cfg(windows)]
    readiness: PlatformReadinessView,
}

/// Shared slots between the blocking model download, the progress poller and
/// the foreground timer that folds both into onboarding state.
#[derive(Default)]
struct ModelDownloadShared {
    result: Mutex<Option<Result<ModelStatusView, String>>>,
    progress: Mutex<Option<ModelStatusView>>,
    stop: AtomicBool,
}

/// The host data OnboardingUi needs at construction.
pub struct OnboardingSeed {
    key_present: bool,
    key_source: Option<String>,
    key_warnings: Vec<String>,
    engine: Engine,
}

impl OnboardingSeed {
    pub fn from_host(host: &Host) -> Self {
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
            key_present,
            key_source,
            key_warnings,
            engine: host.settings().engine,
        }
    }
}

impl OnboardingUi {
    pub fn new(seed: OnboardingSeed, window: &mut Window, cx: &mut Context<MainWindow>) -> Self {
        let OnboardingSeed {
            key_present,
            key_source,
            key_warnings,
            engine,
        } = seed;
        let key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste your ElevenLabs API key")
                .masked(true)
        });
        let mut focus = BTreeMap::new();
        for key in [
            "key_verify_save",
            "key_verify_current",
            "engine",
            "model_download",
            "addon_check",
            "addon_install",
            "snippet_generate",
            "doctor_refresh",
            "finish",
            "skip",
        ] {
            focus.insert(key, cx.focus_handle());
        }
        #[cfg(windows)]
        focus.insert("platform_refresh", cx.focus_handle());
        Self {
            scroll: ScrollHandle::new(),
            focus,
            key_input,
            loaded: false,
            load_started: false,
            loading: false,
            load_error: None,
            engine,
            engine_pending: None,
            page_shown: false,
            key_present,
            key_source,
            key_warnings,
            key_busy: false,
            key_verified: None,
            key_error: None,
            key_notice: None,
            key_clear_pending: false,
            model: ModelUi::default(),
            addon: AddonUi::default(),
            snippet: SnippetUi::default(),
            #[cfg(windows)]
            platform: PlatformUi::default(),
            doctor: DoctorUi::default(),
            action_error: None,
        }
    }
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

fn card(selector: &'static str, title: &'static str) -> gpui::Div {
    div()
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_col()
        .gap_2()
        .w_full()
        .min_w_0()
        .p_4()
        .rounded(px(10.))
        .border_1()
        .border_color(theme::hairline())
        .bg(theme::panel())
        .child(
            div()
                .text_size(px(theme::font_heading()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(title),
        )
}

impl MainWindow {
    pub(super) fn subscribe_onboarding_fields(&mut self, cx: &mut Context<Self>) {
        let key_input = self.onboarding_ui.key_input.clone();
        cx.subscribe(&key_input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.onboarding_start_verify_save_key(cx);
            }
        })
        .detach();
        self.onboarding_ui.page_shown = self.host.read(cx).section() == MainSection::Onboarding;
        let host = self.host.clone();
        cx.observe(&host, |this, host, cx| {
            let (section, engine, error) = {
                let host = host.read(cx);
                (
                    host.section(),
                    host.settings().engine,
                    host.settings_error().map(str::to_string),
                )
            };
            if section != MainSection::Onboarding {
                this.onboarding_ui.page_shown = false;
                return;
            }
            let entered = !this.onboarding_ui.page_shown;
            this.onboarding_ui.page_shown = true;
            this.onboarding_reconcile_engine(engine, error.as_deref(), entered, cx);
        })
        .detach();
    }

    fn onboarding_clear_pending_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.onboarding_ui.key_clear_pending {
            self.onboarding_ui
                .key_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.onboarding_ui.key_clear_pending = false;
        }
    }

    /// Keep the engine choice in step with the host settings without letting a
    /// still-queued write flip the optimistic selection back to the old value.
    /// A rejected write (the host reports a settings error) restores the
    /// authoritative engine instead.
    fn onboarding_reconcile_engine(
        &mut self,
        host_engine: Engine,
        host_error: Option<&str>,
        entered: bool,
        cx: &mut Context<Self>,
    ) {
        let previous = self.onboarding_ui.engine;
        let mut refresh_model = false;
        if entered {
            self.onboarding_ui.engine_pending = None;
            self.onboarding_ui.engine = host_engine;
            self.onboarding_ui.action_error = None;
            if host_engine == Engine::Whisper {
                refresh_model = true;
            }
        } else if self.onboarding_ui.engine == host_engine {
            self.onboarding_ui.engine_pending = None;
        } else if self.onboarding_ui.engine_pending.is_some() {
            if host_error.is_some() {
                self.onboarding_ui.engine = host_engine;
                self.onboarding_ui.engine_pending = None;
                self.onboarding_ui.action_error = None;
                if host_engine == Engine::Whisper {
                    refresh_model = true;
                }
            }
        } else {
            self.onboarding_ui.engine = host_engine;
            self.onboarding_ui.action_error = None;
            if host_engine == Engine::Whisper {
                refresh_model = true;
            }
        }
        if self.onboarding_ui.engine != previous && self.onboarding_ui.engine == Engine::Whisper {
            refresh_model = true;
        }
        // Before the one-time load starts, `ensure_onboarding_loaded` already
        // fetches the model status with the rest of the setup data.
        if refresh_model && self.onboarding_ui.load_started {
            self.onboarding_refresh_model_status(cx);
        }
    }

    fn onboarding_select_engine(&mut self, engine: Engine, cx: &mut Context<Self>) {
        if self.onboarding_ui.engine == engine {
            return;
        }
        self.onboarding_ui.engine = engine;
        self.onboarding_ui.engine_pending = Some(engine);
        self.onboarding_ui.action_error = None;
        self.host.update(cx, |host, _| {
            host.apply_settings(BTreeMap::from([(
                "engine".to_string(),
                engine.as_str().to_string(),
            )]));
        });
        if engine == Engine::Whisper {
            self.onboarding_refresh_model_status(cx);
        }
        cx.notify();
    }

    fn onboarding_model_ready(&self) -> bool {
        self.onboarding_ui
            .model
            .status
            .as_ref()
            .is_some_and(ModelStatusView::is_ready)
    }

    fn onboarding_refresh_model_status(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.model.checking || self.onboarding_ui.model.downloading {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.model.error =
                Some("The app's data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        let model = self.host.read(cx).settings().whisper_model;
        self.onboarding_ui.model.checking = true;
        cx.notify();
        spawn_polled(
            cx,
            move || services.model_status_for(&environment.env, model),
            |this, status, cx| {
                this.onboarding_ui.model.checking = false;
                if !this.onboarding_ui.model.downloading {
                    if status.is_ready() {
                        this.onboarding_ui.model.error = None;
                    }
                    this.onboarding_ui.model.status = Some(status);
                }
                cx.notify();
            },
        );
    }

    /// Explicit, user-started model download. The blocking download runs on
    /// the background executor while a second background task polls status
    /// (the `.part` progress) every 200 ms; a foreground timer folds both into
    /// the card so the GPUI foreground thread never blocks.
    fn onboarding_start_model_download(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.model.downloading {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.model.error =
                Some("The app's data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        let model = self.host.read(cx).settings().whisper_model;
        self.onboarding_ui.model.downloading = true;
        self.onboarding_ui.model.error = None;
        cx.notify();

        let shared = Arc::new(ModelDownloadShared::default());
        let executor = cx.background_executor().clone();
        {
            let shared = Arc::clone(&shared);
            let services = Arc::clone(&services);
            let env = environment.env.clone();
            cx.background_executor()
                .spawn(async move {
                    let result = services.download_model_for(&env, model);
                    *shared
                        .result
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                    shared.stop.store(true, Ordering::Relaxed);
                })
                .detach();
        }
        {
            let shared = Arc::clone(&shared);
            let services = Arc::clone(&services);
            let env = environment.env.clone();
            let poll_model = model;
            let executor = executor.clone();
            cx.background_executor()
                .spawn(async move {
                    while !shared.stop.load(Ordering::Relaxed) {
                        let status = services.model_status_for(&env, poll_model);
                        if shared.stop.load(Ordering::Relaxed) {
                            break;
                        }
                        *shared
                            .progress
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(status);
                        executor.timer(Duration::from_millis(200)).await;
                    }
                })
                .detach();
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(60))
                    .await;
                let result = shared
                    .result
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let progress = shared
                    .progress
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if result.is_none() && progress.is_none() {
                    continue;
                }
                let finished = result.is_some();
                let _ = this.update(cx, |this, cx| {
                    if let Some(result) = result {
                        this.onboarding_ui.model.downloading = false;
                        match result {
                            Ok(status) => {
                                this.onboarding_ui.model.status = Some(status);
                                this.onboarding_ui.model.error = None;
                            }
                            Err(error) => {
                                this.onboarding_ui.model.error = Some(error);
                            }
                        }
                    } else if let Some(status) = progress
                        && this.onboarding_ui.model.downloading
                    {
                        if status.is_ready() {
                            this.onboarding_ui.model.error = None;
                        }
                        this.onboarding_ui.model.status = Some(status);
                    }
                    cx.notify();
                });
                if finished {
                    break;
                }
            }
        })
        .detach();
    }

    fn ensure_onboarding_loaded(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.load_started {
            return;
        }
        self.onboarding_ui.load_started = true;
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.load_error =
                Some("The app's data folder is unavailable in this host.".to_string());
            self.onboarding_ui.loaded = true;
            return;
        };
        let services = self.host.read(cx).panel_services();
        let model = self.host.read(cx).settings().whisper_model;
        #[cfg(not(windows))]
        let shortcut = parse_or_default(&self.host.read(cx).settings().shortcut);
        self.onboarding_ui.loading = true;
        self.onboarding_ui.model.checking = true;
        cx.notify();
        spawn_polled(
            cx,
            move || {
                let loaded_key = key::load(&environment.paths, &environment.env);
                let key = KeyInfo {
                    present: loaded_key.present(),
                    source: loaded_key.source_line(),
                    warnings: loaded_key.warnings.clone(),
                };
                drop(loaded_key);
                let doctor = services.doctor(&environment.env);
                let model = services.model_status_for(&environment.env, model);
                #[cfg(not(windows))]
                {
                    let addon = services.addon_status(&environment.env);
                    let cli_path = services.cli_path(&environment.executable);
                    let snippet =
                        snippet::write_with_shortcut(&environment.paths, &cli_path, &shortcut)
                            .map(|outcome| {
                                (
                                    outcome,
                                    environment.paths.hyprland_snippet_file.clone(),
                                    cli_path,
                                )
                            })
                            .map_err(|error| error.to_string());
                    OnboardingLoad {
                        key,
                        model,
                        addon,
                        doctor,
                        snippet,
                    }
                }
                #[cfg(windows)]
                {
                    let readiness = services.platform_readiness(&environment.env);
                    OnboardingLoad {
                        key,
                        model,
                        doctor,
                        readiness,
                    }
                }
            },
            |this, load, cx| {
                this.onboarding_ui.loading = false;
                this.onboarding_ui.loaded = true;
                this.onboarding_ui.load_error = None;
                this.onboarding_ui.model.checking = false;
                if !this.onboarding_ui.model.downloading {
                    if load.model.is_ready() {
                        this.onboarding_ui.model.error = None;
                    }
                    this.onboarding_ui.model.status = Some(load.model);
                }
                this.onboarding_ui.key_present = load.key.present;
                this.onboarding_ui.key_source = load.key.source.clone();
                this.onboarding_ui.key_warnings = load.key.warnings;
                this.settings_ui.key_present = load.key.present;
                this.settings_ui.key_source = load.key.source;
                this.onboarding_ui.doctor.report = Some(load.doctor);
                this.onboarding_ui.doctor.started = true;
                this.onboarding_ui.doctor.busy = false;
                this.onboarding_ui.doctor.error = None;
                #[cfg(not(windows))]
                {
                    this.onboarding_ui.addon.checking = false;
                    this.onboarding_ui.addon.checking_started = true;
                    match load.addon {
                        Ok(status) => {
                            this.onboarding_ui.addon.status = Some(status);
                            this.onboarding_ui.addon.error = None;
                        }
                        Err(error) => {
                            this.onboarding_ui.addon.status = None;
                            this.onboarding_ui.addon.error = Some(error);
                        }
                    }
                    match load.snippet {
                        Ok((outcome, path, cli_path)) => {
                            this.onboarding_ui.snippet.outcome = Some(outcome);
                            this.onboarding_ui.snippet.path = Some(path);
                            this.onboarding_ui.snippet.cli_path = Some(cli_path);
                            this.onboarding_ui.snippet.error = None;
                            this.onboarding_ui.snippet.generated = true;
                        }
                        Err(error) => {
                            this.onboarding_ui.snippet.error = Some(error);
                            this.onboarding_ui.snippet.generated = false;
                        }
                    }
                    this.onboarding_ui.snippet.busy = false;
                }
                #[cfg(windows)]
                {
                    this.onboarding_ui.platform.busy = false;
                    this.onboarding_ui.platform.error = None;
                    this.onboarding_ui.platform.readiness = Some(load.readiness);
                }
                cx.notify();
            },
        );
    }

    #[cfg(not(windows))]
    fn onboarding_generate_snippet(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.snippet.busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.snippet.error =
                Some("The app's data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        #[cfg(not(windows))]
        let shortcut = parse_or_default(&self.host.read(cx).settings().shortcut);
        self.onboarding_ui.snippet.busy = true;
        self.onboarding_ui.snippet.error = None;
        cx.notify();
        spawn_polled(
            cx,
            move || {
                let cli_path = services.cli_path(&environment.executable);
                snippet::write_with_shortcut(&environment.paths, &cli_path, &shortcut)
                    .map(|outcome| {
                        (
                            outcome,
                            environment.paths.hyprland_snippet_file.clone(),
                            cli_path,
                        )
                    })
                    .map_err(|error| error.to_string())
            },
            |this, result, cx| {
                this.onboarding_ui.snippet.busy = false;
                match result {
                    Ok((outcome, path, cli_path)) => {
                        this.onboarding_ui.snippet.outcome = Some(outcome);
                        this.onboarding_ui.snippet.path = Some(path);
                        this.onboarding_ui.snippet.cli_path = Some(cli_path);
                        this.onboarding_ui.snippet.error = None;
                        this.onboarding_ui.snippet.generated = true;
                    }
                    Err(error) => {
                        this.onboarding_ui.snippet.error = Some(error);
                        this.onboarding_ui.snippet.generated = false;
                    }
                }
                cx.notify();
            },
        );
    }

    fn onboarding_start_verify_save_key(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.engine != Engine::ElevenLabs || self.onboarding_ui.key_busy {
            return;
        }
        let candidate = self
            .onboarding_ui
            .key_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if candidate.is_empty() {
            self.onboarding_ui.key_error = Some("Enter an API key to verify and save.".to_string());
            self.onboarding_ui.key_notice = None;
            self.onboarding_ui.key_verified = None;
            cx.notify();
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.key_error =
                Some("The app data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.onboarding_ui.key_busy = true;
        self.onboarding_ui.key_error = None;
        self.onboarding_ui.key_notice = None;
        self.onboarding_ui.key_verified = None;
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
            |this, outcome, cx| this.finish_onboarding_key_job(outcome, true, cx),
        );
    }

    fn onboarding_start_verify_current_key(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.engine != Engine::ElevenLabs || self.onboarding_ui.key_busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.key_error =
                Some("The app data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.onboarding_ui.key_busy = true;
        self.onboarding_ui.key_error = None;
        self.onboarding_ui.key_notice = None;
        self.onboarding_ui.key_verified = None;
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
            |this, outcome, cx| this.finish_onboarding_key_job(outcome, false, cx),
        );
    }

    fn finish_onboarding_key_job(
        &mut self,
        outcome: KeyJobOutcome,
        save_flow: bool,
        cx: &mut Context<Self>,
    ) {
        self.onboarding_ui.key_busy = false;
        match outcome {
            KeyJobOutcome::Verified {
                model,
                stored,
                store_error,
                key_present,
                source_line,
                warnings,
            } => {
                self.onboarding_ui.key_present = key_present;
                self.onboarding_ui.key_source = source_line.clone();
                self.onboarding_ui.key_warnings = warnings.clone();
                self.settings_ui.key_present = key_present;
                self.settings_ui.key_source = source_line;
                self.settings_ui.key_warnings = warnings;
                if let Some(error) = store_error {
                    self.onboarding_ui.key_error = Some(format!(
                        "The key was verified but could not be saved: {error}"
                    ));
                    self.onboarding_ui.key_notice = None;
                    self.onboarding_ui.key_verified = None;
                } else if save_flow && stored {
                    let env_wins = self
                        .onboarding_ui
                        .key_source
                        .as_deref()
                        .is_some_and(|line| line.contains("environment"));
                    self.onboarding_ui.key_notice = Some(if env_wins {
                        format!(
                            "API key verified with {model} and saved to the key file. ELEVENLABS_API_KEY is set in the environment and still takes precedence."
                        )
                    } else {
                        format!("API key verified with {model} and saved. No audio was uploaded.")
                    });
                    self.onboarding_ui.key_error = None;
                    self.onboarding_ui.key_verified = Some(model);
                    self.onboarding_ui.key_clear_pending = true;
                    self.settings_ui.key_verified = self.onboarding_ui.key_verified.clone();
                    self.settings_ui.key_notice = self.onboarding_ui.key_notice.clone();
                    self.settings_ui.key_error = None;
                } else {
                    self.onboarding_ui.key_notice = Some(format!(
                        "Current key verified with {model}. No audio was uploaded."
                    ));
                    self.onboarding_ui.key_error = None;
                    self.onboarding_ui.key_verified = Some(model);
                }
            }
            KeyJobOutcome::Refused(reason) => {
                self.onboarding_ui.key_error = Some(reason);
                self.onboarding_ui.key_notice = None;
                self.onboarding_ui.key_verified = None;
            }
        }
        cx.notify();
    }

    #[cfg(not(windows))]
    fn onboarding_refresh_addon(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.addon.checking || self.onboarding_ui.addon.installing {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.addon.error =
                Some("The app data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.onboarding_ui.addon.checking = true;
        self.onboarding_ui.addon.checking_started = true;
        self.onboarding_ui.addon.error = None;
        cx.notify();
        spawn_polled(
            cx,
            move || services.addon_status(&environment.env),
            |this, result, cx| {
                this.onboarding_ui.addon.checking = false;
                match result {
                    Ok(status) => {
                        this.onboarding_ui.addon.status = Some(status);
                        this.onboarding_ui.addon.error = None;
                    }
                    Err(error) => {
                        this.onboarding_ui.addon.status = None;
                        this.onboarding_ui.addon.error = Some(error);
                    }
                }
                cx.notify();
            },
        );
    }

    #[cfg(not(windows))]
    fn onboarding_install_addon(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.addon.installing || self.onboarding_ui.addon.checking {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.addon.error =
                Some("The app data folder is unavailable in this host.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.onboarding_ui.addon.installing = true;
        self.onboarding_ui.addon.error = None;
        self.onboarding_ui.addon.notice = None;
        self.onboarding_ui.addon.install_notes.clear();
        cx.notify();
        spawn_polled(
            cx,
            move || services.addon_install(&environment.env),
            |this, result, cx| {
                this.onboarding_ui.addon.installing = false;
                match result {
                    Ok(outcome) => {
                        this.onboarding_ui.addon.apply_install(&outcome);
                    }
                    Err(error) => {
                        this.onboarding_ui.addon.error = Some(error);
                        this.onboarding_ui.addon.notice = None;
                    }
                }
                cx.notify();
            },
        );
    }

    fn onboarding_refresh_doctor(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.doctor.busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.doctor.error =
                Some("Diagnostics need the app's data folder.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.onboarding_ui.doctor.busy = true;
        self.onboarding_ui.doctor.error = None;
        self.onboarding_ui.doctor.started = true;
        cx.notify();
        spawn_polled(
            cx,
            move || services.doctor(&environment.env),
            |this, report, cx| {
                this.onboarding_ui.doctor.report = Some(report);
                this.onboarding_ui.doctor.busy = false;
                this.onboarding_ui.doctor.error = None;
                cx.notify();
            },
        );
    }

    #[cfg(windows)]
    fn onboarding_refresh_platform_readiness(&mut self, cx: &mut Context<Self>) {
        if self.onboarding_ui.platform.busy || self.onboarding_ui.loading {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.onboarding_ui.platform.error =
                Some("Platform readiness needs the app's data folder.".to_string());
            cx.notify();
            return;
        };
        let services = self.host.read(cx).panel_services();
        self.onboarding_ui.platform.busy = true;
        self.onboarding_ui.platform.error = None;
        cx.notify();
        spawn_polled(
            cx,
            move || services.platform_readiness(&environment.env),
            |this, readiness, cx| {
                this.onboarding_ui.platform.busy = false;
                this.onboarding_ui.platform.readiness = Some(readiness);
                this.onboarding_ui.platform.error = None;
                cx.notify();
            },
        );
    }

    #[cfg(not(windows))]
    pub(super) fn onboarding_ready(&self) -> bool {
        let addon_ready = self
            .onboarding_ui
            .addon
            .status
            .as_ref()
            .is_some_and(|status| status.loaded || status.restart_needed);
        let engine_ready = if self.onboarding_ui.engine == Engine::Whisper {
            self.onboarding_model_ready()
        } else {
            self.onboarding_ui.key_present
        };
        engine_ready && addon_ready && self.onboarding_ui.snippet.generated
    }

    #[cfg(windows)]
    pub(super) fn onboarding_ready(&self) -> bool {
        let platform_ready = self
            .onboarding_ui
            .platform
            .readiness
            .as_ref()
            .is_some_and(|readiness| readiness.ready);
        windows_setup_ready(
            self.onboarding_ui.engine,
            self.onboarding_ui.key_present,
            self.onboarding_model_ready(),
            platform_ready,
        )
    }

    #[cfg(not(windows))]
    pub(super) fn onboarding_missing_items(&self) -> Vec<&'static str> {
        let addon_ready = self
            .onboarding_ui
            .addon
            .status
            .as_ref()
            .is_some_and(|status| status.loaded || status.restart_needed);
        let mut missing = Vec::new();
        if self.onboarding_ui.engine == Engine::Whisper {
            if !self.onboarding_model_ready() {
                missing.push("the local Whisper model");
            }
        } else if !self.onboarding_ui.key_present {
            missing.push("an API key");
        }
        if !addon_ready {
            missing.push("the fcitx5 addon");
        }
        if !self.onboarding_ui.snippet.generated {
            missing.push("the dictation shortcut snippet file");
        }
        missing
    }

    #[cfg(windows)]
    pub(super) fn onboarding_missing_items(&self) -> Vec<&'static str> {
        let platform_ready = self
            .onboarding_ui
            .platform
            .readiness
            .as_ref()
            .is_some_and(|readiness| readiness.ready);
        windows_missing_setup_items(
            self.onboarding_ui.engine,
            self.onboarding_ui.key_present,
            self.onboarding_model_ready(),
            platform_ready,
        )
    }

    fn onboarding_finish(&mut self, cx: &mut Context<Self>) {
        if !self.onboarding_ready() {
            let missing = self.onboarding_missing_items().join(", ");
            #[cfg(not(windows))]
            let message = format!(
                "Setup is not ready yet: add {missing}. You can skip for now and continue setup later from History or Settings."
            );
            #[cfg(windows)]
            let message = format!(
                "Setup is not ready yet: still needed {missing}. You can skip for now and continue setup later from History or Settings."
            );
            self.onboarding_ui.action_error = Some(message);
            cx.notify();
            return;
        }
        match self.host.update(cx, |host, cx| host.finish_onboarding(cx)) {
            Ok(()) => {
                self.onboarding_ui.action_error = None;
            }
            Err(error) => {
                self.onboarding_ui.action_error = Some(error);
            }
        }
        cx.notify();
    }

    fn onboarding_skip(&mut self, cx: &mut Context<Self>) {
        self.onboarding_ui.action_error = None;
        self.host.update(cx, |host, cx| host.skip_onboarding(cx));
        cx.notify();
    }
}

#[cfg(not(windows))]
impl AddonUi {
    fn apply_install(&mut self, outcome: &AddonInstallView) {
        self.status = Some(outcome.status.clone());
        self.error = None;
        self.notice = Some(if outcome.changed {
            "Addon files installed (only a systemd user daemon-reload ran; fcitx5 was not restarted).".to_string()
        } else {
            "Addon is already up to date (fcitx5 was not restarted).".to_string()
        });
        self.install_notes = outcome.fallback.clone();
        if let Some(error) = &outcome.daemon_reload_error {
            self.install_notes
                .push(format!("systemd user daemon-reload failed: {error}"));
        }
    }
}

// ---- Windows onboarding copy and pure requirement helpers ----------------

#[cfg(windows)]
const WINDOWS_INTRO: &str = "A short guided first run for Windows: privacy and cost, API key, microphone and capture readiness, dictation shortcut, diagnostics and startup. You can skip and come back from Settings.";
#[cfg(windows)]
const WINDOWS_PRIVACY_COST: &str = "Warp Scribe turns speech into text in the focused app using ElevenLabs Scribe. While you dictate, your microphone audio is sent to ElevenLabs for transcription and may count against your ElevenLabs plan or credits; review your ElevenLabs usage and pricing before relying on it.";
#[cfg(windows)]
const WINDOWS_PRIVACY_LOCAL: &str = "Verifying an API key uses the realtime session_started handshake with no audio upload. History stores text and metadata locally and never audio paths. Successful and empty takes delete their temporary WAV; failed takes stay in a private local spool for retry. Warp Scribe keeps its own history and recordings.";
#[cfg(windows)]
const WINDOWS_PLATFORM_NOTE: &str = "On Windows, Warp Scribe uses native audio capture and Unicode SendInput for text insertion. It does not install an input-method component, edit another app's configuration, or restart another service.";
#[cfg(windows)]
const WINDOWS_KEY_HELP: &str = "A new key is verified in memory with the realtime handshake (no audio upload) before it is stored in Warp Scribe's private key file, protected for your Windows user account with DPAPI. It is never displayed after entry. If ELEVENLABS_API_KEY is set, it wins and is not copied.";
#[cfg(windows)]
const WINDOWS_CAPTURE_HELP: &str = "Warp Scribe records through native Windows audio capture when you press your dictation shortcut (default Ctrl+Shift+Space). Connect or enable a microphone, choose the input in Windows Sound settings, and allow microphone access for desktop apps before dictating. The readiness check below only asks Windows whether a default capture input exists; it does not open the microphone, record sound, or test your speech.";
#[cfg(windows)]
const WINDOWS_RIGHT_ALT_HELP: &str = "By default, press Ctrl+Shift+Space in a normal desktop text field to start dictating; press it again to stop. You can choose another shortcut in Settings → General → Dictation shortcut: a function/navigation key or modifiers plus one key. Windows uses the standard RegisterHotKey mechanism, which reports presses only, so hold-to-talk, Right Alt and AltGr are not part of the Windows trigger. A combination already reserved by Windows or another application is reported in Settings. No separate shortcut file needs to be generated or loaded.";
#[cfg(windows)]
const WINDOWS_ALTGR_HELP: &str = "AltGr is not used for the Windows trigger: the selected hotkey is a normal Windows hotkey and Windows-key combinations are reserved. Other keys and modifiers still type normally in the focused app.";
#[cfg(windows)]
const WINDOWS_INSERTION_HELP: &str = "Final committed segments are typed into the focused app as Unicode text with SendInput, independent of keyboard layout, so Turkish characters and emoji are supported. Insertion happens only while the original external target window still has focus.";
#[cfg(windows)]
const WINDOWS_PREEDIT_HELP: &str = "Volatile partial transcripts stay in the Warp Scribe overlay only. In-target live preedit is not supported on Windows; the Live preedit setting is inert, and apps should not expect underlined text while you speak.";
#[cfg(windows)]
const WINDOWS_FOCUS_HELP: &str = "Warp Scribe runs as a standard desktop app. Elevated or administrator windows, UAC and secure-desktop prompts, and Warp Scribe's own windows are never injection targets. If focus changes, the target cannot be confirmed, or insertion fails, the uncommitted remainder is copied to the clipboard once for you to paste yourself. No blind insertion or synthetic paste chord is sent.";
#[cfg(windows)]
const WINDOWS_READY_TEXT: &str =
    "Setup ready: your API key is present and native Windows input and capture support is ready.";
#[cfg(windows)]
const WINDOWS_READY_TEXT_LOCAL: &str = "Setup ready: the local Whisper model is ready and native Windows input and capture support is ready.";
#[cfg(windows)]
const WINDOWS_SKIP_HINT: &str = "Skipping leaves setup not complete; History keeps a Continue setup link, and you can reopen setup from Settings. Finishing records setup as complete; it never blocks the tray or quit.";

/// The Windows Finish gate: cloud requires the key, local requires the
/// Whisper Medium model, and both require native platform readiness. Addon
/// state, service restarts and generated shortcut files never appear.
#[cfg(windows)]
fn windows_setup_ready(
    engine: Engine,
    key_present: bool,
    model_ready: bool,
    platform_ready: bool,
) -> bool {
    match engine {
        Engine::ElevenLabs => key_present && platform_ready,
        Engine::Whisper => model_ready && platform_ready,
    }
}

#[cfg(windows)]
fn windows_missing_setup_items(
    engine: Engine,
    key_present: bool,
    model_ready: bool,
    platform_ready: bool,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    match engine {
        Engine::ElevenLabs => {
            if !key_present {
                missing.push("an API key");
            }
        }
        Engine::Whisper => {
            if !model_ready {
                missing.push("the local Whisper model");
            }
        }
    }
    if !platform_ready {
        missing.push("Windows input and capture support");
    }
    missing
}

#[cfg(windows)]
fn windows_autostart_description(executable: Option<&std::path::Path>) -> String {
    match executable {
        Some(executable) => format!(
            "Default on: starts Warp Scribe in the background at Windows sign-in by launching {} with --background. Turning it off removes the startup entry. Changing it takes effect live.",
            executable.display()
        ),
        None => "Default on: starts Warp Scribe in the background at Windows sign-in. Turning it off removes the startup entry. Changing it takes effect live.".to_string(),
    }
}

// ---- rendering -------------------------------------------------------------

impl MainWindow {
    #[expect(
        clippy::too_many_arguments,
        reason = "the panel helper mirrors the kit row's id, label, kind, enabled, \
                  focus and action; grouping them into a struct would only move \
                  the positional list to the caller"
    )]
    fn onboarding_action_button(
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
            .onboarding_ui
            .focus
            .get(focus_key)
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let entity = cx.entity();
        keyboard_button(id, label, kind, enabled, &focus, move |_window, cx| {
            entity.update(cx, |this, cx| on_activate(this, cx));
        })
    }

    fn onboarding_key_status_text(&self) -> String {
        let mut text = if self.onboarding_ui.key_present {
            match &self.onboarding_ui.key_source {
                Some(source) => {
                    format!("API key configured ({source}). Presence only; the key is never shown.")
                }
                None => "API key configured. Presence only; the key is never shown.".to_string(),
            }
        } else {
            "No API key configured yet.".to_string()
        };
        if self
            .onboarding_ui
            .key_source
            .as_deref()
            .is_some_and(|line| line.contains("environment"))
        {
            text.push_str(
                " ELEVENLABS_API_KEY is set in the environment and is used directly; Warp Scribe did not copy it into its key file.",
            );
        }
        if !self.onboarding_ui.key_warnings.is_empty() {
            text.push(' ');
            text.push_str(&self.onboarding_ui.key_warnings.join(" "));
        }
        text
    }

    fn onboarding_engine_selector(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let engine = self.onboarding_ui.engine;
        let choices = vec![
            kit::Choice::new(
                "elevenlabs",
                ENGINE_CLOUD_LABEL,
                engine == Engine::ElevenLabs,
            ),
            kit::Choice::new("whisper", ENGINE_LOCAL_LABEL, engine == Engine::Whisper),
        ];
        let keys = vec!["elevenlabs", "whisper"];
        let focus = self
            .onboarding_ui
            .focus
            .get("engine")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let entity = cx.entity();
        keyboard_segmented(
            "onboarding-engine",
            choices,
            keys,
            &focus,
            move |picked, _window, cx| {
                let engine = if picked == "whisper" {
                    Engine::Whisper
                } else {
                    Engine::ElevenLabs
                };
                entity.update(cx, |this, cx| {
                    this.onboarding_select_engine(engine, cx);
                });
            },
        )
    }

    fn onboarding_engine_control(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let selector = self.onboarding_engine_selector(cx);
        div()
            .debug_selector(|| "onboarding-engine".into())
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .text_size(px(theme::font_meta()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child("Dictation engine"),
            )
            .child(selector)
            .into_any_element()
    }

    fn onboarding_model_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let selected_model = self.host.read(cx).settings().whisper_model;
        let status = self.onboarding_ui.model.status.clone();
        let error = self.onboarding_ui.model.error.clone();
        let checking = self.onboarding_ui.model.checking;
        let downloading = self.onboarding_ui.model.downloading;
        let ready = self.onboarding_model_ready();
        let invalid = matches!(status, Some(ModelStatusView::Invalid { .. }));
        let retry = error.is_some() || invalid;
        // Only the UI's own download job disables the action. A `Downloading`
        // status with no job running can be a stale `.part` left by a crashed
        // download, so the button stays enabled to restart it.
        let busy = downloading;
        let status_text = match &status {
            Some(status) => status.summary_line_for(selected_model),
            None if checking || downloading => {
                format!("Checking {} model status…", selected_model.display_name())
            }
            None => format!(
                "{} model status is not available yet.",
                selected_model.display_name()
            ),
        };
        let status_ink = if ready {
            palette::SUCCESS_BRIGHT
        } else if invalid || error.is_some() {
            palette::DANGER
        } else {
            theme::text()
        };
        let download = self.onboarding_action_button(
            "onboarding-model-download",
            if downloading {
                "Downloading…"
            } else if retry {
                "Retry download"
            } else {
                "Download"
            },
            warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
            !busy,
            "model_download",
            cx,
            |this, cx| this.onboarding_start_model_download(cx),
        );
        let model_card_desc = format!(
            "Local dictation uses the pinned whisper.cpp {} model (~{} MB). Download it explicitly here; Warp Scribe never downloads it automatically. You can also place the same verified file under ~/.warp/scribe/models/ yourself.",
            selected_model.file_name(),
            selected_model.size() / 1_000_000
        );
        let mut model_card = card("onboarding-model-card", "Local Whisper model")
            .child(
                div()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(model_card_desc),
            )
            .child(
                div()
                    .debug_selector(|| "onboarding-model-status".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(status_ink)
                    .child(status_text),
            );
        if downloading {
            model_card = model_card.child(
                div()
                    .debug_selector(|| "onboarding-model-progress".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Downloading; progress is read from the partial .part file. Dictation stays offline and the model is never downloaded automatically."),
            );
        }
        if let Some(error) = error {
            model_card = model_card.child(message_line(
                "onboarding-model-error".into(),
                error,
                palette::DANGER,
            ));
        }
        model_card = model_card.child(div().flex().flex_row().child(download));
        model_card.into_any_element()
    }

    pub(super) fn render_onboarding_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.onboarding_clear_pending_input(window, cx);
        let (host_engine, host_error) = {
            let host = self.host.read(cx);
            (
                host.settings().engine,
                host.settings_error().map(str::to_string),
            )
        };
        let entered = !self.onboarding_ui.page_shown;
        self.onboarding_ui.page_shown = true;
        self.onboarding_reconcile_engine(host_engine, host_error.as_deref(), entered, cx);
        self.ensure_onboarding_loaded(cx);
        #[cfg(windows)]
        {
            self.render_windows_onboarding_page(window, cx)
        }
        #[cfg(not(windows))]
        {
            self.render_linux_onboarding_page(window, cx)
        }
    }

    #[cfg(not(windows))]
    fn render_linux_onboarding_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ready = self.onboarding_ready();
        let missing = self.onboarding_missing_items();
        let local = self.onboarding_ui.engine == Engine::Whisper;
        let addon_restart_needed = self
            .onboarding_ui
            .addon
            .status
            .as_ref()
            .is_some_and(|status| status.restart_needed);
        let ready_selector = if ready {
            "onboarding-ready"
        } else {
            "onboarding-not-ready"
        };
        let ready_text = if ready {
            if local {
                "Setup ready: the local Whisper model, the fcitx5 addon and the dictation shortcut snippet file are in place."
                    .to_string()
            } else {
                "Setup ready: the key, the fcitx5 addon and the dictation shortcut snippet file are in place."
                    .to_string()
            }
        } else {
            format!("Not ready yet: still needed {}.", missing.join(", "))
        };
        let manual_step_text = if ready {
            let mut steps = Vec::new();
            if addon_restart_needed {
                steps.push("restart fcitx5 yourself to load the addon");
            }
            steps.push(
                "add the shortcut load line shown below to the end of ~/.config/hypr/hyprland.lua, then reload Hyprland",
            );
            Some(format!(
                "Manual step{} remaining: {}.",
                if steps.len() == 1 { "" } else { "s" },
                steps.join("; ")
            ))
        } else {
            None
        };
        let mut ready_text_column = div().flex().flex_col().gap_1().min_w_0().child(
            div()
                .text_size(px(theme::font_body()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if ready {
                    palette::SUCCESS_BRIGHT
                } else {
                    palette::WARN
                })
                .whitespace_normal()
                .child(ready_text),
        );
        if let Some(note) = manual_step_text {
            ready_text_column = ready_text_column.child(
                div()
                    .debug_selector(|| "onboarding-ready-next-step".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text())
                    .child(note),
            );
        }

        let mut content = div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .min_w_0()
            .max_w(px(shell::READING_WIDTH))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(theme::font_screen_title()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Set up Warp Scribe"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .whitespace_normal()
                            .child(if local {
                                "A short guided first run: disclosure, dictation engine, fcitx5 addon, dictation shortcut, diagnostics and autostart. You can skip and come back from History or Settings."
                            } else {
                                "A short guided first run: disclosure, key, fcitx5 addon, dictation shortcut, diagnostics and autostart. You can skip and come back from History or Settings."
                            }),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || ready_selector.to_string())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if ready {
                        palette::SUCCESS_BRIGHT
                    } else {
                        palette::WARN
                    })
                    .bg(theme::well())
                    .p_3()
                    .child(ready_text_column),
            );

        // 1. Welcome, cost and privacy disclosure.
        content = content.child(
            card("onboarding-welcome", "Welcome to Warp Scribe")
                .child(self.onboarding_engine_control(cx))
                .child(
                div()
                    .debug_selector(|| "onboarding-privacy-disclosure".into())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text())
                            .when(local, |paragraph| {
                                paragraph.debug_selector(|| "onboarding-local-privacy".into())
                            })
                            .child(if local {
                                LOCAL_PRIVACY_COST
                            } else {
                                "Warp Scribe turns speech into text at your cursor using ElevenLabs Scribe. While you dictate, your microphone audio is sent to ElevenLabs for transcription and may count against your ElevenLabs plan or credits; review your ElevenLabs usage and pricing before relying on it."
                            }),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .child(if local {
                                LOCAL_PRIVACY_STORAGE
                            } else {
                                "Verifying an API key uses the realtime session_started handshake with no audio upload. History stores text and metadata locally and never audio paths. Successful and empty takes delete their temporary WAV; failed takes stay in a private local spool for retry. Warp Scribe keeps its own history and recordings."
                            }),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .child("Warp Scribe never edits ~/.config/hypr and never restarts fcitx5. You add the one Hyprland line and restart fcitx5 yourself."),
                    ),
            ),
        );

        // 2. API key (cloud only) or the local model card.
        if !local {
            let key_status = self.onboarding_key_status_text();
            let key_busy = self.onboarding_ui.key_busy;
            let key_present = self.onboarding_ui.key_present;
            let key_input = self.onboarding_ui.key_input.clone();
            let key_error = self.onboarding_ui.key_error.clone();
            let key_notice = self.onboarding_ui.key_notice.clone();
            let key_verified = self.onboarding_ui.key_verified.clone();
            let key_warnings = self.onboarding_ui.key_warnings.clone();
            let verify_save = self.onboarding_action_button(
                "onboarding-key-verify-save",
                if key_busy {
                    "Verifying…"
                } else {
                    "Verify & save"
                },
                warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
                !key_busy,
                "key_verify_save",
                cx,
                |this, cx| this.onboarding_start_verify_save_key(cx),
            );
            let verify_current = self.onboarding_action_button(
                "onboarding-key-verify-current",
                if key_busy {
                    "Verifying…"
                } else {
                    "Verify current key"
                },
                warpui_kit_core::controls::BtnKind::Chip,
                key_present && !key_busy,
                "key_verify_current",
                cx,
                |this, cx| this.onboarding_start_verify_current_key(cx),
            );
            let mut key_card = card("onboarding-key", "API key")
            .child(
                div()
                    .debug_selector(|| "onboarding-key-status".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text())
                    .child(key_status),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("A new key is verified in memory with the realtime handshake (no audio upload) before it is written to ~/.warp/scribe/api-key (0600). It is never displayed after entry. If ELEVENLABS_API_KEY is set, it wins and is not copied."),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(field::text(
                                "onboarding-field-api_key",
                                &key_input,
                                window,
                                cx,
                            )),
                    )
                    .child(verify_save),
            )
            .child(div().flex().flex_row().child(verify_current));
            if let Some(error) = key_error {
                key_card = key_card.child(message_line(
                    "onboarding-key-error".into(),
                    error,
                    palette::DANGER,
                ));
            }
            if let Some(notice) = key_notice {
                key_card = key_card.child(message_line(
                    "onboarding-key-notice".into(),
                    notice,
                    palette::SUCCESS_BRIGHT,
                ));
            } else if key_verified.is_some() {
                key_card = key_card.child(message_line(
                    "onboarding-key-verified".into(),
                    "The key has been verified.".to_string(),
                    theme::text_dim(),
                ));
            }
            if !key_warnings.is_empty() {
                key_card = key_card.child(message_line(
                    "onboarding-key-warnings".into(),
                    key_warnings.join(" "),
                    palette::WARN,
                ));
            }
            content = content.child(key_card);
        } else {
            let model_card = self.onboarding_model_card(cx);
            content = content.child(model_card);
        }

        // 3. fcitx5 addon status and install.
        let addon_checking = self.onboarding_ui.addon.checking;
        let addon_installing = self.onboarding_ui.addon.installing;
        let addon_busy = addon_checking || addon_installing;
        let addon_check = self.onboarding_action_button(
            "onboarding-addon-check",
            if addon_checking {
                "Checking…"
            } else {
                "Check status"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !addon_busy,
            "addon_check",
            cx,
            |this, cx| this.onboarding_refresh_addon(cx),
        );
        let addon_install = self.onboarding_action_button(
            "onboarding-addon-install",
            if addon_installing {
                "Installing…"
            } else {
                "Install addon"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !addon_busy,
            "addon_install",
            cx,
            |this, cx| this.onboarding_install_addon(cx),
        );
        let mut addon_card = card("onboarding-addon", "fcitx5 addon")
            .child(
                div()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("The addon gives Warp Scribe the token-checked fcitx5 commit path. Installing it is user-local and runs only systemd user daemon-reload when its drop-in changes; Warp Scribe never restarts fcitx5."),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(addon_check)
                    .child(addon_install),
            );
        if let Some(error) = self.onboarding_ui.addon.error.clone() {
            addon_card = addon_card.child(message_line(
                "onboarding-addon-error".into(),
                error,
                palette::DANGER,
            ));
        }
        if let Some(notice) = self.onboarding_ui.addon.notice.clone() {
            addon_card = addon_card.child(message_line(
                "onboarding-addon-notice".into(),
                notice,
                palette::SUCCESS_BRIGHT,
            ));
        }
        if let Some(status) = self.onboarding_ui.addon.status.as_ref() {
            addon_card = addon_card.child(
                div()
                    .debug_selector(|| "onboarding-addon-status".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text())
                    .child(status.summary_line()),
            );
            if status.restart_needed {
                addon_card = addon_card.child(
                    div()
                        .debug_selector(|| "onboarding-addon-restart-needed".into())
                        .flex()
                        .flex_col()
                        .gap_1()
                        .w_full()
                        .min_w_0()
                        .p_2()
                        .rounded(px(6.))
                        .bg(theme::well())
                        .border_1()
                        .border_color(palette::WARN)
                        .child(
                            div()
                                .whitespace_normal()
                                .text_size(px(theme::font_body()))
                                .text_color(palette::WARN)
                                .child("Restart fcitx5 yourself to load the addon. Warp Scribe never restarts the service."),
                        ),
                );
            }
            // The summary line and restart box already say whether the addon
            // is loaded or needs a restart; do not print the same sentence a
            // second time as a dim note (owner UI review, 2026-12-16).
            let visible_notes: Vec<&String> = status
                .notes
                .iter()
                .filter(|note| {
                    let lower = note.to_ascii_lowercase();
                    let repeats_summary = (status.loaded
                        && lower.contains("loaded by the running fcitx5"))
                        || (status.restart_needed && lower.starts_with("restart fcitx5"));
                    !repeats_summary
                })
                .collect();
            if !visible_notes.is_empty() {
                let mut notes = div()
                    .debug_selector(|| "onboarding-addon-notes".into())
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .w_full()
                    .min_w_0();
                for note in visible_notes {
                    notes = notes.child(
                        div()
                            .whitespace_normal()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_dim())
                            .child(note.clone()),
                    );
                }
                addon_card = addon_card.child(notes);
            }
            if !status.manual_steps.is_empty() {
                let mut steps = div()
                    .debug_selector(|| "onboarding-addon-manual-steps".into())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w_full()
                    .min_w_0();
                for (index, step) in status.manual_steps.iter().enumerate() {
                    let sel = format!("onboarding-addon-manual-{index}");
                    let selector = SharedString::from(sel.clone());
                    steps = steps.child(
                        div()
                            .id(selector)
                            .debug_selector(move || sel.clone())
                            .whitespace_normal()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_dim())
                            .child(step.clone()),
                    );
                }
                addon_card = addon_card.child(steps);
            }
        }
        if !self.onboarding_ui.addon.install_notes.is_empty() {
            let mut notes = div()
                .debug_selector(|| "onboarding-addon-install-notes".into())
                .flex()
                .flex_col()
                .gap_0p5()
                .w_full()
                .min_w_0();
            for note in &self.onboarding_ui.addon.install_notes {
                notes = notes.child(
                    div()
                        .whitespace_normal()
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(note.clone()),
                );
            }
            addon_card = addon_card.child(notes);
        }
        content = content.child(addon_card);

        // 4. Dictation shortcut snippet (default Right Alt).
        let default_path = self
            .host
            .read(cx)
            .environment()
            .map(|environment| environment.paths.hyprland_snippet_file.clone());
        let snippet_path = self.onboarding_ui.snippet.path.clone().or(default_path);
        let snippet_cli = self.onboarding_ui.snippet.cli_path.clone();
        let snippet_outcome = self.onboarding_ui.snippet.outcome;
        let snippet_error = self.onboarding_ui.snippet.error.clone();
        let snippet_busy = self.onboarding_ui.snippet.busy;
        let snippet_status = if let Some(error) = snippet_error.as_ref() {
            format!("Snippet generation failed: {error}")
        } else if let Some(outcome) = snippet_outcome {
            match outcome {
                WriteOutcome::Written => {
                    "Snippet file generated. Load it with the one line below.".to_string()
                }
                WriteOutcome::Unchanged => {
                    "Snippet file already up to date. Load it with the one line below.".to_string()
                }
            }
        } else if snippet_busy || self.onboarding_ui.loading {
            "Generating the snippet…".to_string()
        } else {
            "Not generated yet.".to_string()
        };
        let regenerate = self.onboarding_action_button(
            "onboarding-snippet-generate",
            if snippet_busy {
                "Generating…"
            } else {
                "Regenerate snippet"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !snippet_busy,
            "snippet_generate",
            cx,
            |this, cx| this.onboarding_generate_snippet(cx),
        );
        let mut snippet_card = card("onboarding-keybinding", "Dictation shortcut snippet")
            .child(
                div()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Warp Scribe generates the standalone native Hyprland Lua snippet for the shortcut selected in Settings → General → Dictation shortcut (default Right Alt), with the installed CLI path; it never edits ~/.config/hypr and never uses Hyprland IPC. The default Right Alt path unbinds the stock ALT + Alt_R pair and selects the right binding at load for US (Alt_R), AltGr (ISO_Level3_Shift) and mixed leading layouts. Any other shortcut is a consuming hold bind."),
            )
            .child(
                div()
                    .debug_selector(|| "onboarding-snippet-status".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(if snippet_error.is_some() {
                        palette::DANGER
                    } else {
                        theme::text()
                    })
                    .child(snippet_status),
            );
        snippet_card = snippet_card
            .child(
                div()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child("Manual step: add this one line at the end of ~/.config/hypr/hyprland.lua, then reload Hyprland yourself."),
            )
            .child(
                div()
                    .debug_selector(|| "onboarding-snippet-line".into())
                    .w_full()
                    .min_w_0()
                    .p_2()
                    .rounded(px(6.))
                    .bg(theme::well())
                    .border_1()
                    .border_color(theme::hairline())
                    .font_family(theme::code_font())
                    .text_size(px(theme::font_mono_meta()))
                    .text_color(theme::text())
                    .whitespace_normal()
                    .child(HYPRLAND_LOAD_LINE),
            )
            .child(
                div()
                    .debug_selector(|| "onboarding-snippet-manual-check".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Then hold the selected shortcut (default Right Alt) in a text field and speak; release to commit. After changing the shortcut, regenerate the snippet and reload Hyprland. If you use altgr-intl or a mixed layout with Right Alt, verify the AltGr binding still accepts text."),
            );
        if let Some(path) = &snippet_path {
            snippet_card = snippet_card.child(
                div()
                    .debug_selector(|| "onboarding-snippet-path".into())
                    .whitespace_normal()
                    .font_family(theme::code_font())
                    .text_size(px(theme::font_mono_meta()))
                    .text_color(theme::text_dim())
                    .child(format!("Snippet file: {}", path.display())),
            );
        }
        if let Some(cli) = &snippet_cli {
            snippet_card = snippet_card.child(
                div()
                    .debug_selector(|| "onboarding-snippet-cli".into())
                    .whitespace_normal()
                    .font_family(theme::code_font())
                    .text_size(px(theme::font_mono_meta()))
                    .text_color(theme::text_dim())
                    .child(format!("Installed CLI: {}", cli.display())),
            );
        }
        snippet_card = snippet_card
            .child(
                div()
                    .debug_selector(|| "onboarding-snippet-layout".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Layout variant, detected by the snippet at load: US, AltGr and mixed leading layouts are handled."),
            )
            .child(div().flex().flex_row().child(regenerate));
        if let Some(error) = snippet_error {
            snippet_card = snippet_card.child(message_line(
                "onboarding-snippet-error".into(),
                error,
                palette::DANGER,
            ));
        }
        content = content.child(snippet_card);

        // 5. Diagnostics.
        let doctor_busy = self.onboarding_ui.doctor.busy;
        let doctor_refresh = self.onboarding_action_button(
            "onboarding-doctor-refresh",
            if doctor_busy {
                "Running…"
            } else {
                "Refresh diagnostics"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !doctor_busy,
            "doctor_refresh",
            cx,
            |this, cx| this.onboarding_refresh_doctor(cx),
        );
        let mut diagnostics_card = card("onboarding-diagnostics", "Diagnostics").child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(doctor_refresh),
        );
        if let Some(error) = self.onboarding_ui.doctor.error.clone() {
            diagnostics_card = diagnostics_card.child(message_line(
                "onboarding-doctor-error".into(),
                error,
                palette::DANGER,
            ));
        } else if let Some(report) = self.onboarding_ui.doctor.report.clone() {
            diagnostics_card = diagnostics_card.child(message_line(
                "onboarding-doctor-summary".into(),
                doctor_summary(&report),
                if report.failed() {
                    palette::DANGER
                } else {
                    theme::text_dim()
                },
            ));
            diagnostics_card =
                diagnostics_card.child(render_doctor_checks(&report, "onboarding-doctor"));
        } else if self.onboarding_ui.doctor.busy || self.onboarding_ui.loading {
            diagnostics_card = diagnostics_card.child(
                div()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Running read-only diagnostics…"),
            );
        }
        content = content.child(diagnostics_card);

        // 6. Autostart and finish/skip actions.
        let start_at_login = self.host.read(cx).settings().start_at_login;
        let entity = cx.entity();
        let autostart_row = kit::switch_row_with_desc(
            "onboarding-switch-start-at-login",
            "Start at login",
            "onboarding-row-start_at_login",
            "Default on: writes the FreeDesktop autostart entry that launches Warp Scribe in the background. Changing it takes effect live.",
            start_at_login,
            true,
            move |on, _window, cx| {
                entity.update(cx, |this, cx| {
                    this.settings_apply_bool("start_at_login", *on, cx);
                });
            },
        );
        let finish = self.onboarding_action_button(
            "onboarding-finish",
            "Finish setup",
            warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
            // Kept activatable so a missing step gets the inline "not ready"
            // explanation instead of a silent dead button.
            true,
            "finish",
            cx,
            |this, cx| this.onboarding_finish(cx),
        );
        let skip = self.onboarding_action_button(
            "onboarding-skip",
            "Skip for now",
            warpui_kit_core::controls::BtnKind::Chip,
            true,
            "skip",
            cx,
            |this, cx| this.onboarding_skip(cx),
        );
        let mut action_card = card("onboarding-actions", "Ready to dictate?").child(autostart_row);
        if !missing.is_empty() {
            let mut list = div()
                .debug_selector(|| "onboarding-missing".into())
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .min_w_0();
            for (index, item) in missing.iter().enumerate() {
                let sel = format!("onboarding-missing-{index}");
                let selector = SharedString::from(sel.clone());
                list = list.child(
                    div()
                        .id(selector)
                        .debug_selector(move || sel.clone())
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(format!("Still needed: {item}")),
                );
            }
            action_card = action_card.child(list);
        }
        if let Some(error) = self.onboarding_ui.action_error.clone() {
            action_card = action_card.child(message_line(
                "onboarding-action-error".into(),
                error,
                palette::DANGER,
            ));
        }
        action_card = action_card
            .child(
                div()
                    .debug_selector(|| "onboarding-skip-hint".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Skipping leaves setup not complete; History keeps a Continue setup link, and finishing once stops the first-run flow."),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(finish)
                    .child(skip),
            );
        content = content.child(action_card);

        let page = div()
            .debug_selector(|| "scribe-onboarding-page".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme::surface())
            .child(
                div()
                    .id("scribe-onboarding-scroll")
                    .debug_selector(|| "scribe-onboarding-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.onboarding_ui.scroll)
                    .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, window, cx| {
                        scroll::consume_wheel(&this.onboarding_ui.scroll, event, window, cx);
                    }))
                    .p(px(shell::DETAIL_PADDING))
                    .child(content),
            );
        page.into_any_element()
    }
}

#[cfg(windows)]
impl MainWindow {
    fn render_windows_onboarding_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ready = self.onboarding_ready();
        let missing = self.onboarding_missing_items();
        let local = self.onboarding_ui.engine == Engine::Whisper;
        let ready_selector = if ready {
            "onboarding-ready"
        } else {
            "onboarding-not-ready"
        };
        let ready_text = if ready {
            if local {
                WINDOWS_READY_TEXT_LOCAL.to_string()
            } else {
                WINDOWS_READY_TEXT.to_string()
            }
        } else {
            format!("Not ready yet: still needed {}.", missing.join(", "))
        };
        let ready_text_column = div().flex().flex_col().gap_1().min_w_0().child(
            div()
                .text_size(px(theme::font_body()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if ready {
                    palette::SUCCESS_BRIGHT
                } else {
                    palette::WARN
                })
                .whitespace_normal()
                .child(ready_text),
        );

        let mut content = div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .min_w_0()
            .max_w(px(shell::READING_WIDTH))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(theme::font_screen_title()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Set up Warp Scribe"),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .child(if local {
                                "A short guided first run for Windows: privacy and cost, dictation engine, microphone and capture readiness, dictation shortcut, diagnostics and startup. You can skip and come back from Settings."
                            } else {
                                WINDOWS_INTRO
                            }),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || ready_selector.to_string())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if ready {
                        palette::SUCCESS_BRIGHT
                    } else {
                        palette::WARN
                    })
                    .bg(theme::well())
                    .p_3()
                    .child(ready_text_column),
            );

        // 1. Welcome, cost and privacy disclosure.
        content = content.child(
            card("onboarding-welcome", "Welcome to Warp Scribe")
                .child(self.onboarding_engine_control(cx))
                .child(
                    div()
                        .debug_selector(|| "onboarding-privacy-disclosure".into())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .whitespace_normal()
                                .text_size(px(theme::font_body()))
                                .text_color(theme::text())
                                .when(local, |paragraph| {
                                    paragraph.debug_selector(|| "onboarding-local-privacy".into())
                                })
                                .child(if local {
                                    LOCAL_PRIVACY_COST
                                } else {
                                    WINDOWS_PRIVACY_COST
                                }),
                        )
                        .child(
                            div()
                                .whitespace_normal()
                                .text_size(px(theme::font_body()))
                                .text_color(theme::text_dim())
                                .child(if local {
                                    LOCAL_PRIVACY_STORAGE
                                } else {
                                    WINDOWS_PRIVACY_LOCAL
                                }),
                        )
                        .child(
                            div()
                                .debug_selector(|| "onboarding-windows-platform-note".into())
                                .whitespace_normal()
                                .text_size(px(theme::font_body()))
                                .text_color(theme::text_dim())
                                .child(WINDOWS_PLATFORM_NOTE),
                        ),
                ),
        );

        // 2. API key (cloud only) or the local model card.
        if !local {
            let key_status = self.onboarding_key_status_text();
            let key_busy = self.onboarding_ui.key_busy;
            let key_present = self.onboarding_ui.key_present;
            let key_input = self.onboarding_ui.key_input.clone();
            let key_error = self.onboarding_ui.key_error.clone();
            let key_notice = self.onboarding_ui.key_notice.clone();
            let key_verified = self.onboarding_ui.key_verified.clone();
            let key_warnings = self.onboarding_ui.key_warnings.clone();
            let verify_save = self.onboarding_action_button(
                "onboarding-key-verify-save",
                if key_busy {
                    "Verifying…"
                } else {
                    "Verify & save"
                },
                warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
                !key_busy,
                "key_verify_save",
                cx,
                |this, cx| this.onboarding_start_verify_save_key(cx),
            );
            let verify_current = self.onboarding_action_button(
                "onboarding-key-verify-current",
                if key_busy {
                    "Verifying…"
                } else {
                    "Verify current key"
                },
                warpui_kit_core::controls::BtnKind::Chip,
                key_present && !key_busy,
                "key_verify_current",
                cx,
                |this, cx| this.onboarding_start_verify_current_key(cx),
            );
            let mut key_card = card("onboarding-key", "API key")
                .child(
                    div()
                        .debug_selector(|| "onboarding-key-status".into())
                        .whitespace_normal()
                        .text_size(px(theme::font_body()))
                        .text_color(theme::text())
                        .child(key_status),
                )
                .child(
                    div()
                        .debug_selector(|| "onboarding-key-storage-note".into())
                        .whitespace_normal()
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(WINDOWS_KEY_HELP),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(div().flex_1().min_w_0().child(field::text(
                            "onboarding-field-api_key",
                            &key_input,
                            window,
                            cx,
                        )))
                        .child(verify_save),
                )
                .child(div().flex().flex_row().child(verify_current));
            if let Some(error) = key_error {
                key_card = key_card.child(message_line(
                    "onboarding-key-error".into(),
                    error,
                    palette::DANGER,
                ));
            }
            if let Some(notice) = key_notice {
                key_card = key_card.child(message_line(
                    "onboarding-key-notice".into(),
                    notice,
                    palette::SUCCESS_BRIGHT,
                ));
            } else if key_verified.is_some() {
                key_card = key_card.child(message_line(
                    "onboarding-key-verified".into(),
                    "The key has been verified.".to_string(),
                    theme::text_dim(),
                ));
            }
            if !key_warnings.is_empty() {
                key_card = key_card.child(message_line(
                    "onboarding-key-warnings".into(),
                    key_warnings.join(" "),
                    palette::WARN,
                ));
            }
            content = content.child(key_card);
        } else {
            let model_card = self.onboarding_model_card(cx);
            content = content.child(model_card);
        }

        // 3. Microphone and native capture readiness (guidance, never a
        // hardware gate on Finish).
        let platform_view = self.onboarding_ui.platform.readiness.clone();
        let platform_error = self
            .onboarding_ui
            .platform
            .error
            .clone()
            .or_else(|| self.onboarding_ui.load_error.clone());
        let platform_busy = self.onboarding_ui.platform.busy
            || (self.onboarding_ui.loading && platform_view.is_none());
        let platform_refresh = self.onboarding_action_button(
            "onboarding-platform-refresh",
            if platform_busy {
                "Checking…"
            } else {
                "Check again"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !platform_busy,
            "platform_refresh",
            cx,
            |this, cx| this.onboarding_refresh_platform_readiness(cx),
        );
        let mut capture_card = card("onboarding-capture", "Microphone and capture").child(
            div()
                .debug_selector(|| "onboarding-capture-guidance".into())
                .whitespace_normal()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_dim())
                .child(WINDOWS_CAPTURE_HELP),
        );
        if let Some(readiness) = platform_view.as_ref() {
            let mut status = div()
                .debug_selector(|| "onboarding-platform-readiness".into())
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(px(theme::font_body()))
                        .text_color(if readiness.ready {
                            theme::text()
                        } else {
                            palette::DANGER
                        })
                        .child(readiness.summary.clone()),
                );
            for (index, note) in readiness.notes.iter().enumerate() {
                let sel = format!("onboarding-platform-note-{index}");
                let selector = SharedString::from(sel.clone());
                status = status.child(
                    div()
                        .id(selector)
                        .debug_selector(move || sel.clone())
                        .whitespace_normal()
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(note.clone()),
                );
            }
            capture_card = capture_card.child(status);
        }
        if let Some(error) = platform_error {
            capture_card = capture_card.child(message_line(
                "onboarding-platform-error".into(),
                error,
                palette::DANGER,
            ));
        } else if platform_view.is_none() {
            capture_card = capture_card.child(
                div()
                    .debug_selector(|| "onboarding-platform-checking".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text())
                    .child("Checking native Windows input and capture readiness…"),
            );
        }
        capture_card = capture_card.child(div().flex().flex_row().child(platform_refresh));
        content = content.child(capture_card);

        // 4. Built-in dictation trigger (default Ctrl+Shift+Space), guarded Unicode insertion and focus /
        // clipboard limits.
        let right_alt_card = card(
            "onboarding-right-alt",
            "Dictation shortcut and text insertion",
        )
        .child(
            div()
                .text_size(px(theme::font_meta()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child("Press the selected shortcut to dictate (default: Ctrl+Shift+Space)"),
        )
        .child(message_line(
            "onboarding-right-alt-guidance".into(),
            WINDOWS_RIGHT_ALT_HELP.to_string(),
            theme::text_dim(),
        ))
        .child(
            div()
                .text_size(px(theme::font_meta()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child("Windows hotkey behavior"),
        )
        .child(message_line(
            "onboarding-altgr-guidance".into(),
            WINDOWS_ALTGR_HELP.to_string(),
            theme::text_dim(),
        ))
        .child(
            div()
                .text_size(px(theme::font_meta()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child("Final text and overlay previews"),
        )
        .child(message_line(
            "onboarding-insertion-guidance".into(),
            WINDOWS_INSERTION_HELP.to_string(),
            theme::text_dim(),
        ))
        .child(message_line(
            "onboarding-preedit-guidance".into(),
            WINDOWS_PREEDIT_HELP.to_string(),
            theme::text_dim(),
        ))
        .child(
            div()
                .text_size(px(theme::font_meta()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child("Focus, elevation and clipboard fallback"),
        )
        .child(message_line(
            "onboarding-focus-guidance".into(),
            WINDOWS_FOCUS_HELP.to_string(),
            theme::text_dim(),
        ));
        content = content.child(right_alt_card);

        // 5. Diagnostics.
        let doctor_busy = self.onboarding_ui.doctor.busy;
        let doctor_refresh = self.onboarding_action_button(
            "onboarding-doctor-refresh",
            if doctor_busy {
                "Running…"
            } else {
                "Refresh diagnostics"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !doctor_busy,
            "doctor_refresh",
            cx,
            |this, cx| this.onboarding_refresh_doctor(cx),
        );
        let mut diagnostics_card = card("onboarding-diagnostics", "Diagnostics").child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(doctor_refresh),
        );
        if let Some(error) = self.onboarding_ui.doctor.error.clone() {
            diagnostics_card = diagnostics_card.child(message_line(
                "onboarding-doctor-error".into(),
                error,
                palette::DANGER,
            ));
        } else if let Some(report) = self.onboarding_ui.doctor.report.clone() {
            diagnostics_card = diagnostics_card.child(message_line(
                "onboarding-doctor-summary".into(),
                doctor_summary(&report),
                if report.failed() {
                    palette::DANGER
                } else {
                    theme::text_dim()
                },
            ));
            diagnostics_card =
                diagnostics_card.child(render_doctor_checks(&report, "onboarding-doctor"));
        } else if self.onboarding_ui.doctor.busy || self.onboarding_ui.loading {
            diagnostics_card = diagnostics_card.child(
                div()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Running read-only diagnostics…"),
            );
        }
        content = content.child(diagnostics_card);

        // 6. Per-user background startup and finish/skip actions.
        let (start_at_login, executable) = {
            let host = self.host.read(cx);
            (
                host.settings().start_at_login,
                host.environment()
                    .map(|environment| environment.executable.clone()),
            )
        };
        let autostart_desc = windows_autostart_description(executable.as_deref());
        let entity = cx.entity();
        let autostart_row = kit::switch_row_with_desc(
            "onboarding-switch-start-at-login",
            "Start at login",
            "onboarding-row-start_at_login",
            autostart_desc,
            start_at_login,
            true,
            move |on, _window, cx| {
                entity.update(cx, |this, cx| {
                    this.settings_apply_bool("start_at_login", *on, cx);
                });
            },
        );
        let finish = self.onboarding_action_button(
            "onboarding-finish",
            "Finish setup",
            warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
            // Activatable even when incomplete so Finish gives the inline
            // not-ready sentence instead of a silent dead button.
            true,
            "finish",
            cx,
            |this, cx| this.onboarding_finish(cx),
        );
        let skip = self.onboarding_action_button(
            "onboarding-skip",
            "Skip for now",
            warpui_kit_core::controls::BtnKind::Chip,
            true,
            "skip",
            cx,
            |this, cx| this.onboarding_skip(cx),
        );
        let mut action_card = card("onboarding-actions", "Ready to dictate?").child(autostart_row);
        if !missing.is_empty() {
            let mut list = div()
                .debug_selector(|| "onboarding-missing".into())
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .min_w_0();
            for (index, item) in missing.iter().enumerate() {
                let sel = format!("onboarding-missing-{index}");
                let selector = SharedString::from(sel.clone());
                list = list.child(
                    div()
                        .id(selector)
                        .debug_selector(move || sel.clone())
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(format!("Still needed: {item}")),
                );
            }
            action_card = action_card.child(list);
        }
        if let Some(error) = self.onboarding_ui.action_error.clone() {
            action_card = action_card.child(message_line(
                "onboarding-action-error".into(),
                error,
                palette::DANGER,
            ));
        }
        action_card = action_card
            .child(
                div()
                    .debug_selector(|| "onboarding-skip-hint".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(WINDOWS_SKIP_HINT),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(finish)
                    .child(skip),
            );
        content = content.child(action_card);

        let page = div()
            .debug_selector(|| "scribe-onboarding-page".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme::surface())
            .child(
                div()
                    .id("scribe-onboarding-scroll")
                    .debug_selector(|| "scribe-onboarding-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.onboarding_ui.scroll)
                    .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, window, cx| {
                        scroll::consume_wheel(&this.onboarding_ui.scroll, event, window, cx);
                    }))
                    .p(px(shell::DETAIL_PADDING))
                    .child(content),
            );
        page.into_any_element()
    }
}

// ---- probe accessors (read-only) -------------------------------------------

impl MainWindow {
    #[doc(hidden)]
    pub fn onboarding_field_focus(&self, key: &str, cx: &App) -> Option<FocusHandle> {
        if key == "api_key" && self.onboarding_ui.engine == Engine::ElevenLabs {
            Some(self.onboarding_ui.key_input.read(cx).focus_handle(cx))
        } else {
            None
        }
    }

    #[doc(hidden)]
    pub fn onboarding_field_value(&self, key: &str, cx: &App) -> Option<String> {
        if key == "api_key" && self.onboarding_ui.engine == Engine::ElevenLabs {
            Some(self.onboarding_ui.key_input.read(cx).value().to_string())
        } else {
            None
        }
    }

    #[doc(hidden)]
    pub fn onboarding_action_focus(&self, key: &str) -> Option<FocusHandle> {
        if self.onboarding_ui.engine == Engine::Whisper
            && matches!(key, "key_verify_save" | "key_verify_current")
        {
            return None;
        }
        self.onboarding_ui.focus.get(key).cloned()
    }

    #[doc(hidden)]
    pub fn onboarding_engine(&self) -> Engine {
        self.onboarding_ui.engine
    }

    /// `(status, error, downloading)` for the local Whisper Medium model card.
    #[doc(hidden)]
    pub fn onboarding_model_state(&self) -> (Option<ModelStatusView>, Option<String>, bool) {
        (
            self.onboarding_ui.model.status.clone(),
            self.onboarding_ui.model.error.clone(),
            self.onboarding_ui.model.downloading,
        )
    }

    #[doc(hidden)]
    pub fn onboarding_model_status(&self) -> Option<ModelStatusView> {
        self.onboarding_ui.model.status.clone()
    }

    #[doc(hidden)]
    pub fn onboarding_key_input_masked(&self, cx: &App) -> bool {
        self.onboarding_ui
            .key_input
            .read(cx)
            .presentation()
            .is_masked()
    }

    /// `(present, source_line, notice, error, busy)`.
    #[doc(hidden)]
    pub fn onboarding_key_state(
        &self,
    ) -> (bool, Option<String>, Option<String>, Option<String>, bool) {
        (
            self.onboarding_ui.key_present,
            self.onboarding_ui.key_source.clone(),
            self.onboarding_ui.key_notice.clone(),
            self.onboarding_ui.key_error.clone(),
            self.onboarding_ui.key_busy,
        )
    }

    #[doc(hidden)]
    pub fn onboarding_is_ready(&self) -> bool {
        self.onboarding_ready()
    }

    #[doc(hidden)]
    pub fn onboarding_missing(&self) -> Vec<&'static str> {
        self.onboarding_missing_items()
    }

    #[doc(hidden)]
    pub fn onboarding_action_error_text(&self) -> Option<String> {
        self.onboarding_ui.action_error.clone()
    }

    #[doc(hidden)]
    pub fn onboarding_addon_state(
        &self,
    ) -> (Option<AddonStatusView>, Option<String>, Option<String>) {
        (
            self.onboarding_ui.addon.status.clone(),
            self.onboarding_ui.addon.error.clone(),
            self.onboarding_ui.addon.notice.clone(),
        )
    }

    #[doc(hidden)]
    pub fn onboarding_doctor_report(&self) -> Option<Report> {
        self.onboarding_ui.doctor.report.clone()
    }

    #[doc(hidden)]
    pub fn onboarding_snippet_state(
        &self,
    ) -> (bool, Option<String>, Option<PathBuf>, Option<PathBuf>) {
        (
            self.onboarding_ui.snippet.generated,
            self.onboarding_ui.snippet.error.clone(),
            self.onboarding_ui.snippet.path.clone(),
            self.onboarding_ui.snippet.cli_path.clone(),
        )
    }

    #[doc(hidden)]
    pub fn onboarding_loaded(&self) -> bool {
        self.onboarding_ui.loaded
    }

    #[cfg(windows)]
    #[doc(hidden)]
    pub fn onboarding_platform_readiness(&self) -> Option<PlatformReadinessView> {
        self.onboarding_ui.platform.readiness.clone()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_finish_requires_only_the_key_and_platform_readiness() {
        assert!(windows_setup_ready(Engine::ElevenLabs, true, false, true));
        assert!(!windows_setup_ready(Engine::ElevenLabs, false, true, true));
        assert!(!windows_setup_ready(Engine::ElevenLabs, true, false, false));
        assert!(!windows_setup_ready(Engine::Whisper, true, false, true));
        assert!(windows_setup_ready(Engine::Whisper, false, true, true));
        assert!(!windows_setup_ready(Engine::Whisper, false, true, false));

        assert!(windows_missing_setup_items(Engine::ElevenLabs, true, false, true).is_empty());
        assert_eq!(
            windows_missing_setup_items(Engine::ElevenLabs, false, true, true),
            vec!["an API key"]
        );
        assert_eq!(
            windows_missing_setup_items(Engine::ElevenLabs, true, false, false),
            vec!["Windows input and capture support"]
        );
        assert_eq!(
            windows_missing_setup_items(Engine::ElevenLabs, false, true, false),
            vec!["an API key", "Windows input and capture support"]
        );
        assert_eq!(
            windows_missing_setup_items(Engine::Whisper, false, false, true),
            vec!["the local Whisper model"]
        );
        assert_eq!(
            windows_missing_setup_items(Engine::Whisper, true, true, false),
            vec!["Windows input and capture support"]
        );
        assert!(windows_missing_setup_items(Engine::Whisper, false, true, true).is_empty());
    }

    #[test]
    fn windows_onboarding_copy_is_platform_honest() {
        let copy = [
            WINDOWS_INTRO,
            WINDOWS_PRIVACY_COST,
            WINDOWS_PRIVACY_LOCAL,
            WINDOWS_PLATFORM_NOTE,
            WINDOWS_KEY_HELP,
            WINDOWS_CAPTURE_HELP,
            WINDOWS_RIGHT_ALT_HELP,
            WINDOWS_ALTGR_HELP,
            WINDOWS_INSERTION_HELP,
            WINDOWS_PREEDIT_HELP,
            WINDOWS_FOCUS_HELP,
            WINDOWS_READY_TEXT,
            WINDOWS_READY_TEXT_LOCAL,
            LOCAL_PRIVACY_COST,
            LOCAL_PRIVACY_STORAGE,
            WINDOWS_SKIP_HINT,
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
            "~/.config",
            "0600",
        ] {
            assert!(
                !copy.contains(linux_only),
                "Windows onboarding copy still mentions {linux_only}"
            );
        }

        assert!(WINDOWS_KEY_HELP.contains("DPAPI"));
        assert!(WINDOWS_KEY_HELP.contains("no audio upload"));
        assert!(WINDOWS_CAPTURE_HELP.contains("native Windows audio capture"));
        assert!(WINDOWS_CAPTURE_HELP.contains("does not open the microphone"));
        assert!(WINDOWS_RIGHT_ALT_HELP.contains("RegisterHotKey"));
        assert!(WINDOWS_RIGHT_ALT_HELP.contains("press it again to stop"));
        assert!(WINDOWS_ALTGR_HELP.contains("AltGr is not used"));
        assert!(WINDOWS_ALTGR_HELP.contains("Windows-key combinations are reserved"));
        assert!(WINDOWS_INSERTION_HELP.contains("Unicode"));
        assert!(WINDOWS_INSERTION_HELP.contains("SendInput"));
        assert!(WINDOWS_INSERTION_HELP.contains("original external target"));
        assert!(WINDOWS_PREEDIT_HELP.contains("overlay only"));
        assert!(WINDOWS_PREEDIT_HELP.contains("not supported on Windows"));
        assert!(WINDOWS_PREEDIT_HELP.contains("inert"));
        assert!(WINDOWS_FOCUS_HELP.contains("Elevated"));
        assert!(WINDOWS_FOCUS_HELP.contains("UAC"));
        assert!(WINDOWS_FOCUS_HELP.contains("secure-desktop"));
        assert!(WINDOWS_FOCUS_HELP.contains("own windows"));
        assert!(WINDOWS_FOCUS_HELP.contains("clipboard once"));
        assert!(WINDOWS_FOCUS_HELP.contains("No blind insertion"));
        assert!(WINDOWS_FOCUS_HELP.contains("synthetic paste chord"));
    }

    #[test]
    fn windows_autostart_guidance_names_the_executable_and_background_flag() {
        let with_executable = windows_autostart_description(Some(std::path::Path::new(
            r"C:\Program Files\Warp Scribe\warp-scribe.exe",
        )));
        assert!(with_executable.contains("Windows sign-in"));
        assert!(with_executable.contains(r"C:\Program Files\Warp Scribe\warp-scribe.exe"));
        assert!(with_executable.contains("--background"));
        assert!(with_executable.contains("removes the startup entry"));
        let fallback = windows_autostart_description(None);
        assert!(fallback.contains("Windows sign-in"));
        assert!(!fallback.contains("--background"));
    }
}
