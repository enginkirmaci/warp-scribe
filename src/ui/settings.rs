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
//! shown, logged or stored in panel state. Diagnostics, import-report parsing
//! and addon checks run through the `PanelServices` seam off the UI thread.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, FontWeight, IntoElement,
    KeyDownEvent, ScrollHandle, SharedString, Window, div, px,
};
use gpui_kit::component::input::{InputEvent, InputState};
use warp_scribe_core::doctor::{Level, Report};
use warp_scribe_core::import::{FieldOutcome, ImportReport, ImportStatus, KeyImportOutcome};
use warp_scribe_core::key;
use warp_scribe_core::settings as core_settings;
use warp_scribe_core::settings::Settings;
use warpui_kit_core::palette;
use warpui_kit_core::settings as kit;
use warpui_kit_core::shell;
use warpui_kit_core::{field, scroll};

use super::widgets::{keyboard_button, keyboard_segmented};
use super::window::MainWindow;
use crate::host::{Host, MainSection};
use crate::panel::{KeyJobOutcome, run_key_job};
use crate::theme;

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
            Self::Diagnostics => "Doctor and import report",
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

/// Import-report state rendered in Diagnostics (and reusable by onboarding).
#[derive(Default)]
pub struct ImportUi {
    pub report: Option<ImportReport>,
    pub error: Option<String>,
    pub loaded: bool,
    pub busy: bool,
}

/// The app-owned state of the Settings view.
pub struct SettingsUi {
    pub section: SettingsSection,
    pub scroll: ScrollHandle,
    pub focus: BTreeMap<&'static str, FocusHandle>,
    // text fields
    pub model: Entity<InputState>,
    pub language: Entity<InputState>,
    pub vad: Entity<InputState>,
    pub keyterms: Entity<InputState>,
    pub secondary_languages: Entity<InputState>,
    pub keepalive: Entity<InputState>,
    pub commit_timeout: Entity<InputState>,
    pub paste_settle: Entity<InputState>,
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
    // diagnostics/import
    pub doctor: DoctorUi,
    pub import: ImportUi,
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
            "segment:commit",
            "segment:inject",
            "segment:clipboard",
            "open_onboarding",
            "open_history",
            "open_diagnostics",
            "doctor_refresh",
            "import_refresh",
            "resume_media",
            "verify_current_key",
            "verify_save_key",
            "history_clear",
            "history_clear_confirm",
            "history_clear_cancel",
            "continue_setup",
        ] {
            focus.insert(key, cx.focus_handle());
        }

        Self {
            section: SettingsSection::General,
            scroll: ScrollHandle::new(),
            focus,
            model,
            language,
            vad,
            keyterms,
            secondary_languages,
            keepalive,
            commit_timeout,
            paste_settle,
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
            doctor: DoctorUi::default(),
            import: ImportUi::default(),
        }
    }

    fn text_field_list(&self) -> Vec<(&'static str, Entity<InputState>)> {
        vec![
            ("model", self.model.clone()),
            ("language", self.language.clone()),
            ("vad_silence_threshold_secs", self.vad.clone()),
            ("keyterms", self.keyterms.clone()),
            ("secondary_languages", self.secondary_languages.clone()),
            ("keepalive_interval_ms", self.keepalive.clone()),
            ("commit_timeout_ms", self.commit_timeout.clone()),
            ("paste_settle_ms", self.paste_settle.clone()),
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
        "model" => core_settings::validate_model(raw),
        "language" => core_settings::validate_language(raw),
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

/// Human lines for the one-time import report. The report never contains the
/// key value; these lines only name outcomes, paths and reasons.
pub fn import_summary_lines(report: &ImportReport) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "Import status: {}",
        import_status_label(report.status)
    ));
    lines.push(format!(
        "Old config: {} ({})",
        report.old_config,
        if report.old_config_present {
            "present"
        } else {
            "not found"
        }
    ));
    if let Some(error) = &report.error {
        lines.push(format!("Error: {error}"));
    }
    if let Some(parser_error) = &report.parser_error {
        lines.push(format!("Parser error: {parser_error}"));
    }
    lines.push(format!(
        "Settings: {}",
        if report.settings_written {
            format!("written to {}", report.settings_path)
        } else {
            "not written".to_string()
        }
    ));
    if let Some(language) = &report.language {
        lines.push(format!(
            "Language: old `{}` → `{}` ({})",
            language.old, language.imported, language.reason
        ));
    }
    let mut key_line = format!("API key: {}", key_outcome_label(report.key.outcome));
    if report.key.written {
        key_line.push_str(" (copied into the private key file)");
    }
    if let Some(source) = &report.key.source {
        key_line.push_str(&format!("; source: {source}"));
    }
    if let Some(reason) = &report.key.reason {
        key_line.push_str(&format!("; {reason}"));
    }
    lines.push(key_line);
    for field in &report.keys {
        match field.outcome {
            FieldOutcome::Imported => {
                lines.push(format!("Setting `{}`: imported", field.key));
            }
            FieldOutcome::Mapped => {
                let new_key = field.new_key.as_deref().unwrap_or("?");
                let mut line = format!("Setting `{}` → `{new_key}`: mapped", field.key);
                if let Some(reason) = &field.reason {
                    line.push_str(&format!(" ({reason})"));
                }
                lines.push(line);
            }
            FieldOutcome::Skipped => {
                let mut line = format!("Setting `{}`: skipped", field.key);
                if let Some(reason) = &field.reason {
                    line.push_str(&format!(" ({reason})"));
                }
                lines.push(line);
            }
            FieldOutcome::Unknown => {
                let mut line = format!("Unknown setting `{}`: not imported", field.key);
                if let Some(reason) = &field.reason {
                    line.push_str(&format!(" ({reason})"));
                }
                lines.push(line);
            }
            FieldOutcome::Absent => {}
        }
    }
    lines.push(report.notes.history.clone());
    lines.push(report.notes.audio.clone());
    lines
}

fn import_status_label(status: ImportStatus) -> &'static str {
    match status {
        ImportStatus::Imported => "imported",
        ImportStatus::NothingToImport => "nothing to import",
        ImportStatus::NeedsConfirmation => "existing settings need confirmation",
        ImportStatus::AlreadyImported => "already imported",
        ImportStatus::MalformedConfig => "malformed old config",
        ImportStatus::Failed => "failed",
    }
}

fn key_outcome_label(outcome: KeyImportOutcome) -> &'static str {
    match outcome {
        KeyImportOutcome::Imported => "imported from old key source",
        KeyImportOutcome::FoundInEnv => "found in the environment (no copy)",
        KeyImportOutcome::Missing => "missing",
        KeyImportOutcome::SkippedExisting => "skipped (existing key file)",
        KeyImportOutcome::WriteFailed => "write failed",
        KeyImportOutcome::NotChecked => "not checked",
    }
}

/// Read the import report file without ever exposing raw file contents in an
/// error. A missing report is `Ok(None)`.
pub fn read_import_report(path: &std::path::Path) -> Result<Option<ImportReport>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read the import report: {error}")),
    };
    match serde_json::from_slice::<ImportReport>(&bytes) {
        Ok(report) => Ok(Some(report)),
        Err(error) => Err(format!(
            "the import report is not valid JSON at line {}, column {}",
            error.line(),
            error.column()
        )),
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

/// Rendered import-report summary lines in a recessed well; never raw HTML or
/// a key value.
pub fn render_import_lines(
    lines: &[String],
    selector: &'static str,
    empty: &'static str,
) -> AnyElement {
    let mut panel = div()
        .id(selector)
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .min_w_0()
        .p_2()
        .rounded(px(6.))
        .bg(theme::well())
        .border_1()
        .border_color(theme::hairline());
    if lines.is_empty() {
        panel = panel.child(
            div()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_dim())
                .whitespace_normal()
                .child(empty),
        );
    }
    for (index, line) in lines.iter().enumerate() {
        let line_sel = format!("{selector}-line-{index}");
        panel = panel.child(
            div()
                .id(SharedString::from(format!("{selector}-line-id-{index}")))
                .debug_selector(move || line_sel.clone())
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text())
                .child(line.clone()),
        );
    }
    panel.into_any_element()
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
        "commit" => settings.commit.clone(),
        "inject" => settings.inject.as_str().to_string(),
        "clipboard" => settings.clipboard.as_str().to_string(),
        _ => String::new(),
    }
}

fn display_value(settings: &Settings, key: &str) -> String {
    match key {
        "model" => settings.model.clone(),
        "language" => settings.language.clone(),
        "vad_silence_threshold_secs" => settings.vad_silence_threshold_secs.to_string(),
        "keyterms" => settings.keyterms.join(", "),
        "secondary_languages" => settings.secondary_languages.join(", "),
        "keepalive_interval_ms" => settings.keepalive_interval_ms.to_string(),
        "commit_timeout_ms" => settings.commit_timeout_ms.to_string(),
        "paste_settle_ms" => settings.paste_settle_ms.to_string(),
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
            "vad_silence_threshold_secs" => Some(ui.vad.clone()),
            "keyterms" => Some(ui.keyterms.clone()),
            "secondary_languages" => Some(ui.secondary_languages.clone()),
            "keepalive_interval_ms" => Some(ui.keepalive.clone()),
            "commit_timeout_ms" => Some(ui.commit_timeout.clone()),
            "paste_settle_ms" => Some(ui.paste_settle.clone()),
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
        if section == SettingsSection::Diagnostics {
            if !self.settings_ui.doctor.started && !self.settings_ui.doctor.busy {
                self.settings_refresh_doctor(cx);
            }
            if !self.settings_ui.import.loaded && !self.settings_ui.import.busy {
                self.settings_refresh_import(cx);
            }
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

    fn settings_refresh_import(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.import.busy {
            return;
        }
        let Some(environment) = self.host.read(cx).environment().cloned() else {
            self.settings_ui.import.error =
                Some("The import report needs the app's data folder.".to_string());
            self.settings_ui.import.loaded = true;
            cx.notify();
            return;
        };
        self.settings_ui.import.busy = true;
        self.settings_ui.import.error = None;
        cx.notify();
        spawn_polled(
            cx,
            move || read_import_report(&environment.paths.import_report_file),
            |this, result, cx| {
                this.settings_ui.import.busy = false;
                this.settings_ui.import.loaded = true;
                match result {
                    Ok(report) => {
                        this.settings_ui.import.report = report;
                        this.settings_ui.import.error = None;
                    }
                    Err(error) => {
                        this.settings_ui.import.report = None;
                        this.settings_ui.import.error = Some(error);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Start the two-step history clear confirmation (armed -> confirm). The
    /// confirm runs through the core's history path off the foreground thread.
    pub(super) fn history_clear_arm(&mut self, cx: &mut Context<Self>) {
        self.history_clear_armed = true;
        self.history_error = None;
        self.history_notice = None;
        cx.notify();
    }

    pub(super) fn history_clear_cancel(&mut self, cx: &mut Context<Self>) {
        self.history_clear_armed = false;
        cx.notify();
    }

    pub(super) fn history_clear_confirm(&mut self, cx: &mut Context<Self>) {
        if self.history_clearing {
            return;
        }
        self.history_clear_armed = false;
        self.history_clearing = true;
        self.history_error = None;
        self.history_notice = None;
        let core = self.host.read(cx).core_backend();
        cx.notify();
        spawn_polled(
            cx,
            move || core.history_clear(true),
            |this, result, cx| {
                this.history_clearing = false;
                match result {
                    Ok(count) => {
                        this.history_error = None;
                        this.history_notice = Some(format!(
                            "Cleared {count} history {}.",
                            if count == 1 { "entry" } else { "entries" }
                        ));
                    }
                    Err(error) => {
                        this.history_error = Some(error);
                        this.history_notice = None;
                    }
                }
                cx.notify();
            },
        );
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
        if active == SettingsSection::Diagnostics {
            if !self.settings_ui.doctor.started && !self.settings_ui.doctor.busy {
                self.settings_refresh_doctor(cx);
            }
            if !self.settings_ui.import.loaded && !self.settings_ui.import.busy {
                self.settings_refresh_import(cx);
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
        let keys: &'static [&'static str] = Box::leak(keys.into_boxed_slice());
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
        push!(self.settings_switch_row(
            "start_at_login",
            "Start at login",
            "Write the FreeDesktop autostart entry (--background). Takes effect live.",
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
                    .child("A new key is verified in memory with the free realtime handshake (no audio upload) before it is stored in the private key file. It is never displayed again."),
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
                            .child(field::text("settings-field-api_key", &key_input, window, cx)),
                    )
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
        }
        if key_verified.is_some() {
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
        let open_import = self.settings_action_button(
            "settings-open-import",
            "Open import report",
            warpui_kit_core::controls::BtnKind::Chip,
            true,
            "open_diagnostics",
            cx,
            |this, cx| this.select_settings_section(SettingsSection::Diagnostics, cx),
        );
        push!(kit::row_with_desc(
            row_id("import_report"),
            "Import report",
            "The one-time omarchy-scribe import outcome, shown readably in Diagnostics.",
            open_import,
            first,
        ));

        let _ = first;
        rows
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
        rows.push(
            div()
                .debug_selector(|| "settings-provider-note".into())
                .pb_2()
                .min_w_0()
                .whitespace_normal()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_dim())
                .child("One provider: ElevenLabs Scribe Realtime. If the server rejects the configured model as unavailable, a live take retries once with scribe_v2_realtime; batch retries use scribe_v3, then scribe_v2. The background filter, multilang mode and keepalive options are Scribe v3 Live only and are omitted on the fallback model.")
                .into_any_element(),
        );
        push!(self.settings_text_row(
            "model",
            "Model",
            "Live model id (1–64 letters, digits, `.`, `_` or `-`). The fallback is automatic and is never a second provider.",
            first,
            window,
            cx,
        ));
        push!(self.settings_text_row(
            "language",
            "Language",
            "`auto` lets Scribe detect the language, or use a 2–3 letter code such as `tr`.",
            first,
            window,
            cx,
        ));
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
        push!(self.settings_text_row(
            "max_session_secs",
            "Max session (seconds)",
            "Positive integer. Stop recording at this limit even if the hold key was not released; the take is still transcribed.",
            first,
            window,
            cx,
        ));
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
        push!(self.settings_segmented_row(
            "inject",
            "Injection mode",
            "How text reaches the focused app. Auto inserts live through the token-checked fcitx5 addon and copies when no context is available; live never pastes; deferred inserts once at stop when the target token is still current.",
            "settings-inject",
            "segment:inject",
            &[("auto", "Auto"), ("live", "Live"), ("deferred", "Deferred")],
            first,
            cx,
        ));
        push!(self.settings_switch_row(
            "live_preedit",
            "Live preedit",
            "Show the volatile partial transcript as underlined fcitx5 preedit while speaking. Off still commits final segments live.",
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
        push!(self.settings_text_row(
            "commit_timeout_ms",
            "Commit timeout (ms)",
            "100–5000. How long one fcitx5 addon D-Bus call may take before it is reported as commit_failed.",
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
                .child("T06 Option A (owner-approved for v0.1): no-input-context and focus-loss cases are clipboard-only. No synthetic key chord is sent, so `clipboard = restore` and `paste_settle_ms` are guarded-paste-only and currently inert; the transcript stays on the clipboard.")
                .into_any_element(),
        );
        push!(self.settings_segmented_row(
            "clipboard",
            "Clipboard policy",
            "keep leaves the transcript on the clipboard. restore is inert under the approved T06 Option A clipboard-only route: no paste or restore is attempted.",
            "settings-clipboard",
            "segment:clipboard",
            &[("keep", "Keep"), ("restore", "Restore")],
            first,
            cx,
        ));
        push!(self.settings_text_row(
            "paste_settle_ms",
            "Paste settle (ms)",
            "Guarded-paste-only and currently inert: under the v0.1 clipboard-only route no synthetic paste is sent, so this delay is not used.",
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
        push!(self.settings_switch_row(
            "tones",
            "Tones",
            "Play the generated start/stop/error cues. A missing pw-play is non-fatal.",
            first,
            cx,
        ));
        push!(self.settings_switch_row(
            "pause_media",
            "Pause media",
            "Pause playing MPRIS media while a dictation runs and give it back afterwards; players that cannot pause are muted. Off disables pausing; a leftover crash ticket is still recovered on start.",
            first,
            cx,
        ));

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
                    .child("Players currently held by the media pause ticket (identity and mode only; device volume is never exposed). State updates after a take and after Resume."),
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

        let import_busy = self.settings_ui.import.busy;
        let refresh_import = self.settings_action_button(
            "settings-import-refresh",
            if import_busy {
                "Loading…"
            } else {
                "Refresh report"
            },
            warpui_kit_core::controls::BtnKind::Chip,
            !import_busy,
            "import_refresh",
            cx,
            |this, cx| this.settings_refresh_import(cx),
        );
        let mut import_control = div()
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
                    .child("The one-time omarchy-scribe import report: mapped and skipped settings, the transformed language and the skipped old history/audio. The report never contains a key value."),
            )
            .child(div().flex().flex_row().child(refresh_import));
        if let Some(error) = self.settings_ui.import.error.clone() {
            import_control = import_control.child(message_line(
                "settings-import-error".into(),
                error,
                palette::DANGER,
            ));
        } else if let Some(report) = self.settings_ui.import.report.as_ref() {
            let lines = import_summary_lines(report);
            import_control = import_control.child(render_import_lines(
                &lines,
                "settings-import-report",
                "No old data was found to import.",
            ));
        } else if self.settings_ui.import.loaded {
            import_control = import_control.child(message_line(
                "settings-import-empty".into(),
                "No import report found.".to_string(),
                theme::text_dim(),
            ));
        }
        push!(kit::stack_row(
            row_id("import"),
            "Import report",
            import_control,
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
    pub fn settings_import_lines(&self) -> Vec<String> {
        self.settings_ui
            .import
            .report
            .as_ref()
            .map(import_summary_lines)
            .unwrap_or_default()
    }

    #[doc(hidden)]
    pub fn settings_doctor_report(&self) -> Option<Report> {
        self.settings_ui.doctor.report.clone()
    }

    #[doc(hidden)]
    pub fn settings_import_loaded(&self) -> bool {
        self.settings_ui.import.loaded
    }
}
