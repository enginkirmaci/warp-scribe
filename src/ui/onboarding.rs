//! First-run onboarding (T32): welcome and cost/privacy disclosure, API key
//! entry or imported/env key, the one-time import report, fcitx5 addon
//! status/install (never restarting the service), the generated Right Alt
//! snippet and its one owner-owned load line, diagnostics, autostart and the
//! ready/not-ready state.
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

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, FontWeight, IntoElement,
    ScrollHandle, SharedString, Window, div, px,
};
use gpui_kit::component::input::{InputEvent, InputState};
use warp_scribe_core::doctor::Report;
use warp_scribe_core::import::ImportReport;
use warp_scribe_core::key;
use warp_scribe_core::snippet::{self, HYPRLAND_LOAD_LINE, WriteOutcome};
use warpui_kit_core::palette;
use warpui_kit_core::settings as kit;
use warpui_kit_core::{field, scroll, shell};

use super::settings::{
    DoctorUi, ImportUi, doctor_summary, import_summary_lines, read_import_report,
    render_doctor_checks, render_import_lines, spawn_polled,
};
use super::widgets::keyboard_button;
use super::window::MainWindow;
use crate::host::Host;
use crate::panel::{AddonInstallView, AddonStatusView, KeyJobOutcome, run_key_job};
use crate::theme;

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

/// The app-owned state of the first-run/setup page.
pub struct OnboardingUi {
    pub scroll: ScrollHandle,
    pub focus: BTreeMap<&'static str, FocusHandle>,
    pub key_input: Entity<InputState>,
    pub loaded: bool,
    pub load_started: bool,
    pub loading: bool,
    pub load_error: Option<String>,
    pub key_present: bool,
    pub key_source: Option<String>,
    pub key_warnings: Vec<String>,
    pub key_busy: bool,
    pub key_verified: Option<String>,
    pub key_error: Option<String>,
    pub key_notice: Option<String>,
    pub key_clear_pending: bool,
    pub import: ImportUi,
    pub addon: AddonUi,
    pub snippet: SnippetUi,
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
    import: Result<Option<ImportReport>, String>,
    addon: Result<AddonStatusView, String>,
    doctor: Report,
    snippet: Result<(WriteOutcome, PathBuf, PathBuf), String>,
}

/// The host data OnboardingUi needs at construction.
pub struct OnboardingSeed {
    key_present: bool,
    key_source: Option<String>,
    key_warnings: Vec<String>,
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
        }
    }
}

impl OnboardingUi {
    pub fn new(seed: OnboardingSeed, window: &mut Window, cx: &mut Context<MainWindow>) -> Self {
        let OnboardingSeed {
            key_present,
            key_source,
            key_warnings,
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
            "addon_check",
            "addon_install",
            "snippet_generate",
            "doctor_refresh",
            "finish",
            "skip",
        ] {
            focus.insert(key, cx.focus_handle());
        }
        Self {
            scroll: ScrollHandle::new(),
            focus,
            key_input,
            loaded: false,
            load_started: false,
            loading: false,
            load_error: None,
            key_present,
            key_source,
            key_warnings,
            key_busy: false,
            key_verified: None,
            key_error: None,
            key_notice: None,
            key_clear_pending: false,
            import: ImportUi::default(),
            addon: AddonUi::default(),
            snippet: SnippetUi::default(),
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
    }

    fn onboarding_clear_pending_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.onboarding_ui.key_clear_pending {
            self.onboarding_ui
                .key_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.onboarding_ui.key_clear_pending = false;
        }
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
        self.onboarding_ui.loading = true;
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
                let import = read_import_report(&environment.paths.import_report_file);
                let addon = services.addon_status(&environment.env);
                let doctor = services.doctor(&environment.env);
                let cli_path = services.cli_path(&environment.executable);
                let snippet = snippet::write(&environment.paths, &cli_path)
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
                    import,
                    addon,
                    doctor,
                    snippet,
                }
            },
            |this, load, cx| {
                this.onboarding_ui.loading = false;
                this.onboarding_ui.loaded = true;
                this.onboarding_ui.load_error = None;
                this.onboarding_ui.key_present = load.key.present;
                this.onboarding_ui.key_source = load.key.source.clone();
                this.onboarding_ui.key_warnings = load.key.warnings;
                this.settings_ui.key_present = load.key.present;
                this.settings_ui.key_source = load.key.source;
                this.onboarding_ui.import.loaded = true;
                match load.import {
                    Ok(report) => {
                        this.onboarding_ui.import.report = report;
                        this.onboarding_ui.import.error = None;
                    }
                    Err(error) => {
                        this.onboarding_ui.import.report = None;
                        this.onboarding_ui.import.error = Some(error);
                    }
                }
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
                this.onboarding_ui.doctor.report = Some(load.doctor);
                this.onboarding_ui.doctor.started = true;
                this.onboarding_ui.doctor.busy = false;
                this.onboarding_ui.doctor.error = None;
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
                cx.notify();
            },
        );
    }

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
        self.onboarding_ui.snippet.busy = true;
        self.onboarding_ui.snippet.error = None;
        cx.notify();
        spawn_polled(
            cx,
            move || {
                let cli_path = services.cli_path(&environment.executable);
                snippet::write(&environment.paths, &cli_path)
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
        if self.onboarding_ui.key_busy {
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
        if self.onboarding_ui.key_busy {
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

    pub(super) fn onboarding_ready(&self) -> bool {
        let addon_ready = self
            .onboarding_ui
            .addon
            .status
            .as_ref()
            .is_some_and(|status| status.loaded || status.restart_needed);
        self.onboarding_ui.key_present && addon_ready && self.onboarding_ui.snippet.generated
    }

    pub(super) fn onboarding_missing_items(&self) -> Vec<&'static str> {
        let addon_ready = self
            .onboarding_ui
            .addon
            .status
            .as_ref()
            .is_some_and(|status| status.loaded || status.restart_needed);
        let mut missing = Vec::new();
        if !self.onboarding_ui.key_present {
            missing.push("an API key");
        }
        if !addon_ready {
            missing.push("the fcitx5 addon");
        }
        if !self.onboarding_ui.snippet.generated {
            missing.push("the Right Alt snippet file");
        }
        missing
    }

    fn onboarding_finish(&mut self, cx: &mut Context<Self>) {
        if !self.onboarding_ready() {
            let missing = self.onboarding_missing_items().join(", ");
            self.onboarding_ui.action_error = Some(format!(
                "Setup is not ready yet: add {missing}. You can skip for now and continue setup later from History or Settings."
            ));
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

    pub(super) fn render_onboarding_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.onboarding_clear_pending_input(window, cx);
        self.ensure_onboarding_loaded(cx);

        let ready = self.onboarding_ready();
        let missing = self.onboarding_missing_items();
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
            "Setup ready: the key, the fcitx5 addon and the Right Alt snippet file are in place."
                .to_string()
        } else {
            format!("Not ready yet: still needed {}.", missing.join(", "))
        };
        let manual_step_text = if ready {
            let mut steps = Vec::new();
            if addon_restart_needed {
                steps.push("restart fcitx5 yourself to load the addon");
            }
            steps.push(
                "add the Right Alt load line shown below to the end of ~/.config/hypr/hyprland.lua, then reload Hyprland",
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
                            .child("A short guided first run: disclosure, key, import report, fcitx5 addon, Right Alt keybinding, diagnostics and autostart. You can skip and come back from History or Settings."),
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
            card("onboarding-welcome", "Welcome to Warp Scribe").child(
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
                            .child("Warp Scribe turns speech into text at your cursor using ElevenLabs Scribe. While you dictate, your microphone audio is sent to ElevenLabs for transcription and may count against your ElevenLabs plan or credits; review your ElevenLabs usage and pricing before relying on it."),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .child("Verifying an API key uses the realtime session_started handshake with no audio upload. History stores text and metadata locally and never audio paths. Successful and empty takes delete their temporary WAV; failed takes stay in a private local spool for retry. Old history and recordings are never imported."),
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

        // 2. API key.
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

        // 3. Old-data import report.
        let mut import_card = card("onboarding-import", "Import from omarchy-scribe");
        if let Some(error) = self.onboarding_ui.import.error.clone() {
            import_card = import_card.child(message_line(
                "onboarding-import-error".into(),
                error,
                palette::DANGER,
            ));
        } else if let Some(report) = self.onboarding_ui.import.report.as_ref() {
            let lines = import_summary_lines(report);
            import_card = import_card.child(render_import_lines(
                &lines,
                "onboarding-import-report",
                "No old data was found to import.",
            ));
        } else if self.onboarding_ui.loading {
            import_card = import_card.child(
                div()
                    .debug_selector(|| "onboarding-import-loading".into())
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Reading the import report…"),
            );
        } else {
            import_card = import_card.child(message_line(
                "onboarding-import-empty".into(),
                "No import report found; nothing from omarchy-scribe was imported.".to_string(),
                theme::text_dim(),
            ));
        }
        content = content.child(import_card);

        // 4. fcitx5 addon status and install.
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

        // 5. Right Alt keybinding snippet.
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
        let mut snippet_card = card("onboarding-keybinding", "Right Alt keybinding")
            .child(
                div()
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child("Warp Scribe generates the standalone native Hyprland Lua snippet with the installed CLI path; it never edits ~/.config/hypr and never uses Hyprland IPC. The snippet unbinds the stock ALT + Alt_R pair and selects the right binding at load for US (Alt_R), AltGr (ISO_Level3_Shift) and mixed leading layouts."),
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
                    .child("Then hold Right Alt in a text field and speak; release to commit. If you use altgr-intl or a mixed layout, verify the AltGr binding still accepts text."),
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

        // 6. Diagnostics.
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

        // 7. Autostart and finish/skip actions.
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

// ---- probe accessors (read-only) -------------------------------------------

impl MainWindow {
    #[doc(hidden)]
    pub fn onboarding_field_focus(&self, key: &str, cx: &App) -> Option<FocusHandle> {
        if key == "api_key" {
            Some(self.onboarding_ui.key_input.read(cx).focus_handle(cx))
        } else {
            None
        }
    }

    #[doc(hidden)]
    pub fn onboarding_field_value(&self, key: &str, cx: &App) -> Option<String> {
        if key == "api_key" {
            Some(self.onboarding_ui.key_input.read(cx).value().to_string())
        } else {
            None
        }
    }

    #[doc(hidden)]
    pub fn onboarding_action_focus(&self, key: &str) -> Option<FocusHandle> {
        self.onboarding_ui.focus.get(key).cloned()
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
    pub fn onboarding_import_lines(&self) -> Vec<String> {
        self.onboarding_ui
            .import
            .report
            .as_ref()
            .map(import_summary_lines)
            .unwrap_or_default()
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
}
