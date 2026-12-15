//! One-time read-only import from the old omarchy-scribe settings and key.
//!
//! The importer reads the old TOML config, its key sources and the old desktop
//! language file, and never writes, moves or removes anything under the old
//! tree. It maps every old key with a direct equivalent 1:1, renames
//! `osd` to `show_popup`, resolves an old `language = "auto"` against the old
//! desktop language file when one is available, skips `keep_audio` and
//! `key_file`, reports unknown fields, and never imports the old history or
//! failed audio.
//!
//! A malformed old config imports nothing and records its parser error. The
//! old API key is copied into the new `0600` key file only when the
//! environment does not already provide one; the key value never appears in
//! the report, an error or a log. Existing new settings require explicit
//! confirmation, and a written report marks the one-time import as done.
//! Ported behaviour from omarchy-scribe's `config.rs` (MIT; see NOTICE).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::key::{self, ApiKey, ENV_KEY};
use crate::paths::{Env, Paths, write_private_atomic};
use crate::settings::{
    Settings, parse_clipboard_mode, parse_inject_mode, validate_commit, validate_commit_timeout,
    validate_keepalive, validate_keyterms, validate_language, validate_max_session_secs,
    validate_model, validate_retention_days, validate_retention_entries,
    validate_secondary_languages, validate_vad,
};

/// The report file inside `~/.warp/scribe`.
pub const REPORT_FILE: &str = "import-omarchy-scribe.json";
/// The report's own schema version.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// Every setting the old `config.toml` knew, in a stable order. Used both for
/// per-key outcomes and to recognise unknown fields.
pub const OLD_KEYS: [&str; 25] = [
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
    "live_preedit",
    "hold_live",
    "commit_timeout_ms",
    "clipboard",
    "paste_settle_ms",
    "osd",
    "tones",
    "pause_media",
    "max_session_secs",
    "keep_audio",
    "history",
    "history_retention_days",
    "history_retention_entries",
    "key_file",
];

/// How the one-time import ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    /// Settings and/or the key were imported and the report was written.
    Imported,
    /// No old config or key files exist; nothing was touched.
    NothingToImport,
    /// New settings already exist; explicit confirmation is required.
    NeedsConfirmation,
    /// A previous *completed* import report exists; nothing was touched.
    /// A report whose status is [`MalformedConfig`](Self::MalformedConfig) or
    /// [`Failed`](Self::Failed) is not a completion marker: the next default
    /// startup tries the import again once the old config is fixed.
    AlreadyImported,
    /// The old config is not valid TOML; nothing was imported. The parser
    /// error (line/column/message only, never source values) is recorded in
    /// the report, but this status does not complete the one-time import.
    MalformedConfig,
    /// The old config could not be read or the new settings could not be
    /// written; nothing was imported. Like `MalformedConfig`, this does not
    /// complete the one-time import and is retried on the next default run.
    Failed,
}

impl ImportStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Imported => "imported",
            Self::NothingToImport => "nothing_to_import",
            Self::NeedsConfirmation => "needs_confirmation",
            Self::AlreadyImported => "already_imported",
            Self::MalformedConfig => "malformed_config",
            Self::Failed => "failed",
        }
    }
}

/// Options for the importer. The default is the one-time first-use run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportOptions {
    /// Explicitly allow replacing existing new settings/key and re-importing
    /// over a previous report.
    pub confirm_overwrite: bool,
}

impl ImportOptions {
    /// The default one-time run: never overwrite existing new files.
    pub fn first_run() -> Self {
        Self::default()
    }

    /// An explicitly confirmed re-import.
    pub fn confirmed() -> Self {
        Self {
            confirm_overwrite: true,
        }
    }
}

/// What happened to one old config key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldOutcome {
    /// Imported 1:1 under the same name.
    Imported,
    /// Imported under a new name (`osd` -> `show_popup`, or a resolved
    /// `language = "auto"`).
    Mapped,
    /// Present in the old config but deliberately not imported.
    Skipped,
    /// A field this importer does not know; reported, never imported.
    Unknown,
    /// Not present in the old config; the new default applies.
    Absent,
}

/// One old key's outcome in the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldReport {
    pub key: String,
    pub outcome: FieldOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How the API key was resolved. The key itself is never recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyImportOutcome {
    /// Copied from an old key source into the new `0600` key file.
    Imported,
    /// `ELEVENLABS_API_KEY` already provides the key; nothing was written.
    FoundInEnv,
    /// No key was found; settings import still succeeded.
    Missing,
    /// A new key file already exists and confirmation was not given.
    SkippedExisting,
    /// Writing the new key file failed; no key text is in the reason.
    WriteFailed,
    /// The key was not examined (malformed config, confirmation needed, etc.).
    NotChecked,
}

/// The report's key section: outcome, source name and whether a file was
/// written, never the key value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyImport {
    pub outcome: KeyImportOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub written: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl KeyImport {
    fn not_checked(reason: impl Into<String>) -> Self {
        Self {
            outcome: KeyImportOutcome::NotChecked,
            source: None,
            written: false,
            path: None,
            reason: Some(reason.into()),
        }
    }
}

/// How an old `language = "auto"` was resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageResolution {
    pub old: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_code: Option<String>,
    pub imported: String,
    pub reason: String,
}

/// The explicit "old history/audio was not imported" notes the card requires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportNotes {
    pub old_history_present: bool,
    pub old_history_imported: bool,
    pub old_history_path: String,
    pub history: String,
    pub old_recordings_present: bool,
    pub old_recordings_imported: bool,
    pub old_recordings_path: String,
    pub audio: String,
}

impl ImportNotes {
    fn inspect(paths: &Paths) -> Self {
        let history_path = &paths.old.history_file;
        let recordings_path = &paths.old.recordings_dir;
        let old_history_present = history_path.is_file();
        let old_recordings_present = recordings_path.is_dir();
        Self {
            old_history_present,
            old_history_imported: false,
            old_history_path: history_path.display().to_string(),
            history: if old_history_present {
                format!(
                    "Old history at {} was not imported; Warp Scribe starts a fresh history.",
                    history_path.display()
                )
            } else {
                format!(
                    "No old history file at {}; nothing was imported.",
                    history_path.display()
                )
            },
            old_recordings_present,
            old_recordings_imported: false,
            old_recordings_path: recordings_path.display().to_string(),
            audio: if old_recordings_present {
                format!(
                    "Old recordings at {} were not imported; only new takes use Warp Scribe's private spool.",
                    recordings_path.display()
                )
            } else {
                format!(
                    "No old recordings folder at {}; nothing was imported.",
                    recordings_path.display()
                )
            },
        }
    }
}

/// The `import-omarchy-scribe.json` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub schema_version: u32,
    pub status: ImportStatus,
    pub imported_at: String,
    pub old_config: String,
    pub old_config_present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parser_error: Option<String>,
    pub settings_written: bool,
    pub settings_path: String,
    pub key: KeyImport,
    pub keys: Vec<FieldReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<LanguageResolution>,
    pub notes: ImportNotes,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ImportReport {
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// True when the report carries a readable error.
    pub fn failed(&self) -> bool {
        matches!(
            self.status,
            ImportStatus::MalformedConfig | ImportStatus::Failed
        )
    }
}

/// The result of one importer call: the process status plus the report.
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    pub status: ImportStatus,
    pub report: ImportReport,
    pub report_path: PathBuf,
    /// Whether `import-omarchy-scribe.json` was written by this call.
    pub report_written: bool,
}

impl ImportOutcome {
    pub fn needs_confirmation(&self) -> bool {
        self.status == ImportStatus::NeedsConfirmation
    }

    pub fn imported(&self) -> bool {
        self.status == ImportStatus::Imported
    }
}

/// Run the one-time importer with the default (non-overwriting) options.
pub fn import(paths: &Paths, env: &Env) -> ImportOutcome {
    run(paths, env, &ImportOptions::default())
}

/// Run the importer. This is the function the first-use startup path calls
/// before loading settings.
///
/// A previous report with status `Imported` (or `AlreadyImported`) marks the
/// one-time import as completed and is a no-op without explicit confirmation.
/// A report from a malformed or failed attempt is written for diagnosis but
/// does **not** count as completed: the next default startup retries once the
/// old config is fixed (or reports the same error again).
pub fn run(paths: &Paths, env: &Env, options: &ImportOptions) -> ImportOutcome {
    let confirm = options.confirm_overwrite;
    let old_config_present = paths.old.config_file.exists();
    let old_key_present = paths.old.key_file.exists() || paths.old.legacy_key_file.exists();

    // Nothing from the old install exists: leave the new tree alone.
    if !old_config_present && !old_key_present {
        let report = baseline(paths, ImportStatus::NothingToImport);
        return outcome(paths, report, false);
    }

    // One-time marker: only a completed report (not a parser error or a
    // failed attempt) means the import already ran. A malformed/failed report
    // stays on disk for diagnosis; the next default startup retries.
    if paths.import_report_file.exists() && !confirm {
        if let Ok(text) = fs::read_to_string(&paths.import_report_file)
            && let Ok(report) = serde_json::from_str::<ImportReport>(&text)
            && !report.failed()
        {
            let mut outcome = outcome(paths, report, false);
            outcome.status = ImportStatus::AlreadyImported;
            return outcome;
        }
        // An unreadable report or a malformed/failed one is not a completed
        // import: fall through to the attempt below (existing new settings are
        // still protected by the confirmation check).
    }

    // Existing new settings are never overwritten without explicit consent.
    if paths.settings_file.exists() && !confirm {
        let mut report = baseline(paths, ImportStatus::NeedsConfirmation);
        report.key = KeyImport {
            outcome: KeyImportOutcome::NotChecked,
            source: None,
            written: false,
            path: None,
            reason: Some(
                "existing Warp Scribe settings require explicit confirmation to overwrite"
                    .to_string(),
            ),
        };
        return outcome(paths, report, false);
    }

    // Read and parse the old config. It is only ever read.
    let mut old_key_file: Option<PathBuf> = None;
    let mut language: Option<LanguageResolution> = None;
    let mut keys: Vec<FieldReport> = Vec::new();
    let mut settings = Settings::default();

    if old_config_present {
        let text = match fs::read_to_string(&paths.old.config_file) {
            Ok(text) => text,
            Err(error) => {
                let mut report = baseline(paths, ImportStatus::Failed);
                report.error = Some(format!(
                    "cannot read the old config {}: {error}",
                    paths.old.config_file.display()
                ));
                report.key = KeyImport::not_checked("the old config could not be read");
                return finish(paths, report);
            }
        };
        let table: toml::Table = match toml::from_str(&text) {
            Ok(table) => table,
            Err(error) => {
                let mut report = baseline(paths, ImportStatus::MalformedConfig);
                report.parser_error = Some(parser_error(&text, &error));
                report.key = KeyImport::not_checked("the old config could not be parsed");
                report.keys = OLD_KEYS
                    .iter()
                    .map(|key| FieldReport {
                        key: (*key).to_string(),
                        outcome: FieldOutcome::Skipped,
                        new_key: None,
                        reason: Some(
                            "old config could not be parsed; nothing imported".to_string(),
                        ),
                    })
                    .collect();
                return finish(paths, report);
            }
        };

        for key in OLD_KEYS {
            let Some(value) = table.get(key) else {
                keys.push(FieldReport {
                    key: key.to_string(),
                    outcome: FieldOutcome::Absent,
                    new_key: None,
                    reason: Some(
                        "not present in the old config; the new default applies".to_string(),
                    ),
                });
                continue;
            };
            let mapped = import_field(key, value, &mut settings, &paths.old.language_file);
            if key == "key_file"
                && let toml::Value::String(path) = value
            {
                let path = PathBuf::from(path.trim());
                old_key_file = Some(if path.is_absolute() {
                    path
                } else {
                    paths.old.config_dir.join(path)
                });
            }
            if let Some(resolution) = mapped.language {
                language = Some(resolution);
            }
            keys.push(FieldReport {
                key: key.to_string(),
                outcome: mapped.outcome,
                new_key: mapped.new_key.map(str::to_string),
                reason: mapped.reason,
            });
        }

        // Unknown fields are reported by name only — never by value, which
        // could be a hand-written secret.
        for key in table.keys() {
            if !OLD_KEYS.contains(&key.as_str()) {
                keys.push(FieldReport {
                    key: key.clone(),
                    outcome: FieldOutcome::Unknown,
                    new_key: None,
                    reason: Some("unknown old field; not imported".to_string()),
                });
            }
        }
    } else {
        keys = OLD_KEYS
            .iter()
            .map(|key| FieldReport {
                key: (*key).to_string(),
                outcome: FieldOutcome::Absent,
                new_key: None,
                reason: Some("no old config file was found; the new default applies".to_string()),
            })
            .collect();
    }

    let mut report = baseline(paths, ImportStatus::Imported);
    report.keys = keys;
    report.language = language;

    // Write the mapped settings first. A failure leaves the key untouched and
    // reports the reason; the old tree is never involved.
    if old_config_present {
        match settings.save(&paths.settings_file) {
            Ok(()) => report.settings_written = true,
            Err(error) => {
                report.status = ImportStatus::Failed;
                report.error = Some(format!("cannot write the new settings: {error}"));
                report.key = KeyImport::not_checked(
                    "the new settings could not be written; the key was not imported",
                );
                return finish(paths, report);
            }
        }
    }

    report.key = import_key(paths, env, old_key_file, confirm);
    if report.status == ImportStatus::Imported {
        report.error = None;
    }
    finish(paths, report)
}

/// Write the report and wrap it in an [`ImportOutcome`]. A report write
/// failure is reported in `report_written` and on the in-memory report; the
/// settings/key work that already succeeded is not undone.
fn finish(paths: &Paths, mut report: ImportReport) -> ImportOutcome {
    let mut written = false;
    let mut bytes = match serde_json::to_vec_pretty(&report) {
        Ok(bytes) => bytes,
        Err(error) => {
            report.error = Some(format!("cannot encode the import report: {error}"));
            return outcome(paths, report, false);
        }
    };
    bytes.push(b'\n');
    if let Err(error) = write_private_atomic(&paths.import_report_file, &bytes) {
        report.error = Some(format!(
            "cannot write the import report {}: {error}",
            paths.import_report_file.display()
        ));
    } else {
        written = true;
    }
    outcome(paths, report, written)
}

fn outcome(paths: &Paths, report: ImportReport, report_written: bool) -> ImportOutcome {
    ImportOutcome {
        status: report.status,
        report,
        report_path: paths.import_report_file.clone(),
        report_written,
    }
}

fn baseline(paths: &Paths, status: ImportStatus) -> ImportReport {
    ImportReport {
        schema_version: REPORT_SCHEMA_VERSION,
        status,
        imported_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        old_config: paths.old.config_file.display().to_string(),
        old_config_present: paths.old.config_file.exists(),
        parser_error: None,
        settings_written: false,
        settings_path: paths.settings_file.display().to_string(),
        key: KeyImport::not_checked("not attempted"),
        keys: Vec::new(),
        language: None,
        notes: ImportNotes::inspect(paths),
        error: None,
    }
}

/// Summarise a TOML syntax error by message and position only: the parser's
/// own display includes the offending source line, which could hold a secret
/// in a hand-edited config. The report must never echo config values.
fn parser_error(text: &str, error: &toml::de::Error) -> String {
    let message = error.message();
    match error.span().and_then(|span| line_column(text, span.start)) {
        Some((line, column)) => {
            format!("invalid TOML at line {line}, column {column}: {message}")
        }
        None => format!("invalid TOML: {message}"),
    }
}

/// One-based (line, column) for a byte offset, or `None` when the offset is
/// past the text or not on a UTF-8 character boundary. The TOML parser's span
/// can name a byte inside a multibyte character; slicing there would panic,
/// and a parser diagnostic must never crash the import.
fn line_column(text: &str, offset: usize) -> Option<(usize, usize)> {
    let offset = offset.min(text.len());
    let before = text.get(..offset)?;
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = before[line_start..].chars().count() + 1;
    Some((line, column))
}

struct MappedField {
    outcome: FieldOutcome,
    new_key: Option<&'static str>,
    reason: Option<String>,
    language: Option<LanguageResolution>,
}

fn imported(key: &'static str) -> MappedField {
    MappedField {
        outcome: FieldOutcome::Imported,
        new_key: Some(key),
        reason: None,
        language: None,
    }
}

fn skipped(reason: impl Into<String>) -> MappedField {
    MappedField {
        outcome: FieldOutcome::Skipped,
        new_key: None,
        reason: Some(reason.into()),
        language: None,
    }
}

fn as_bool(value: &toml::Value, key: &str) -> Result<bool, String> {
    match value {
        toml::Value::Boolean(flag) => Ok(*flag),
        _ => Err(format!("{key} must be a boolean")),
    }
}

fn as_string<'a>(value: &'a toml::Value, key: &str) -> Result<&'a str, String> {
    match value {
        toml::Value::String(text) => Ok(text.as_str()),
        _ => Err(format!("{key} must be a string")),
    }
}

fn as_u64(value: &toml::Value, key: &str) -> Result<u64, String> {
    match value {
        toml::Value::Integer(number) if *number >= 0 => Ok(*number as u64),
        toml::Value::Integer(_) => Err(format!("{key} must be a non-negative integer")),
        _ => Err(format!("{key} must be an integer")),
    }
}

fn as_f64(value: &toml::Value, key: &str) -> Result<f64, String> {
    match value {
        toml::Value::Float(number) => Ok(*number),
        toml::Value::Integer(number) => Ok(*number as f64),
        _ => Err(format!("{key} must be a number")),
    }
}

fn as_string_array(value: &toml::Value, key: &str) -> Result<Vec<String>, String> {
    match value {
        toml::Value::Array(items) => {
            let mut strings = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    toml::Value::String(text) => strings.push(text.clone()),
                    _ => return Err(format!("{key} must be an array of strings")),
                }
            }
            Ok(strings)
        }
        _ => Err(format!("{key} must be an array of strings")),
    }
}

fn import_field(
    key: &'static str,
    value: &toml::Value,
    settings: &mut Settings,
    language_file: &Path,
) -> MappedField {
    match key {
        "model" => match as_string(value, key).and_then(validate_model) {
            Ok(model) => {
                settings.model = model;
                imported("model")
            }
            Err(reason) => skipped(reason),
        },
        "language" => import_language(value, settings, language_file),
        "commit" => match as_string(value, key).and_then(validate_commit) {
            Ok(commit) => {
                settings.commit = commit;
                imported("commit")
            }
            Err(reason) => skipped(reason),
        },
        "vad_silence_threshold_secs" => match as_f64(value, key).and_then(validate_vad) {
            Ok(vad) => {
                settings.vad_silence_threshold_secs = vad;
                imported("vad_silence_threshold_secs")
            }
            Err(reason) => skipped(reason),
        },
        "keyterms" => match as_string_array(value, key).and_then(|list| validate_keyterms(&list)) {
            Ok(terms) => {
                settings.keyterms = terms;
                imported("keyterms")
            }
            Err(reason) => skipped(reason),
        },
        "filter_background_audio" => map_bool(key, value, &mut settings.filter_background_audio),
        "multilang_mode" => map_bool(key, value, &mut settings.multilang_mode),
        "reconnect_context" => map_bool(key, value, &mut settings.reconnect_context),
        "live_preedit" => map_bool(key, value, &mut settings.live_preedit),
        "hold_live" => map_bool(key, value, &mut settings.hold_live),
        "tones" => map_bool(key, value, &mut settings.tones),
        "pause_media" => map_bool(key, value, &mut settings.pause_media),
        "history" => map_bool(key, value, &mut settings.history),
        "secondary_languages" => {
            match as_string_array(value, key).and_then(|list| validate_secondary_languages(&list)) {
                Ok(languages) => {
                    settings.secondary_languages = languages;
                    imported("secondary_languages")
                }
                Err(reason) => skipped(reason),
            }
        }
        "keepalive_interval_ms" => match as_u64(value, key).and_then(validate_keepalive) {
            Ok(ms) => {
                settings.keepalive_interval_ms = ms;
                imported("keepalive_interval_ms")
            }
            Err(reason) => skipped(reason),
        },
        "inject" => match as_string(value, key).and_then(parse_inject_mode) {
            Ok(mode) => {
                settings.inject = mode;
                imported("inject")
            }
            Err(reason) => skipped(reason),
        },
        "commit_timeout_ms" => match as_u64(value, key).and_then(validate_commit_timeout) {
            Ok(ms) => {
                settings.commit_timeout_ms = ms;
                imported("commit_timeout_ms")
            }
            Err(reason) => skipped(reason),
        },
        "clipboard" => match as_string(value, key).and_then(parse_clipboard_mode) {
            Ok(mode) => {
                settings.clipboard = mode;
                imported("clipboard")
            }
            Err(reason) => skipped(reason),
        },
        "paste_settle_ms" => match as_u64(value, key) {
            Ok(ms) => {
                settings.paste_settle_ms = ms;
                imported("paste_settle_ms")
            }
            Err(reason) => skipped(reason),
        },
        "osd" => match as_bool(value, key) {
            Ok(flag) => {
                settings.show_popup = flag;
                MappedField {
                    outcome: FieldOutcome::Mapped,
                    new_key: Some("show_popup"),
                    reason: Some("osd renamed to show_popup".to_string()),
                    language: None,
                }
            }
            Err(reason) => skipped(reason),
        },
        "max_session_secs" => match as_u64(value, key).and_then(validate_max_session_secs) {
            Ok(secs) => {
                settings.max_session_secs = secs;
                imported("max_session_secs")
            }
            Err(reason) => skipped(reason),
        },
        "history_retention_days" => match as_u64(value, key).and_then(validate_retention_days) {
            Ok(days) => {
                settings.history_retention_days = days;
                imported("history_retention_days")
            }
            Err(reason) => skipped(reason),
        },
        "history_retention_entries" => match as_u64(value, key).and_then(|entries| {
            usize::try_from(entries)
                .map_err(|_| "history_retention_entries is too large".to_string())
                .and_then(validate_retention_entries)
        }) {
            Ok(entries) => {
                settings.history_retention_entries = entries;
                imported("history_retention_entries")
            }
            Err(reason) => skipped(reason),
        },
        "keep_audio" => skipped(
            "successful audio is no longer kept; keep_audio was removed and old audio is not imported",
        ),
        "key_file" => skipped(
            "the API key is imported through key resolution; key_file is not a Warp Scribe setting",
        ),
        other => skipped(format!("unknown old field `{other}`; not imported")),
    }
}

fn map_bool(key: &'static str, value: &toml::Value, target: &mut bool) -> MappedField {
    match as_bool(value, key) {
        Ok(flag) => {
            *target = flag;
            imported(key)
        }
        Err(reason) => skipped(reason),
    }
}

fn import_language(
    value: &toml::Value,
    settings: &mut Settings,
    language_file: &Path,
) -> MappedField {
    let old = match value {
        toml::Value::String(text) => text.trim().to_string(),
        _ => {
            return skipped("language must be a string; the new default `auto` applies");
        }
    };
    let desktop_file = language_file.display().to_string();
    if old.eq_ignore_ascii_case("auto") {
        let (imported, resolved_code, reason) = match resolve_desktop_language(language_file) {
            DesktopLanguage::Missing => (
                "auto".to_string(),
                None,
                "old language=auto had no old desktop language file; imported language=auto (Scribe detects)"
                    .to_string(),
            ),
            DesktopLanguage::Unreadable => (
                "auto".to_string(),
                None,
                "the old desktop language file could not be read; imported language=auto (Scribe detects)"
                    .to_string(),
            ),
            DesktopLanguage::Empty => (
                "auto".to_string(),
                None,
                "the old desktop language file was empty; imported language=auto (Scribe detects)"
                    .to_string(),
            ),
            DesktopLanguage::English => (
                "auto".to_string(),
                None,
                "the old desktop language was English, which the old app treated as automatic detection; imported language=auto keeps that"
                    .to_string(),
            ),
            DesktopLanguage::Code(code) => (
                code.clone(),
                Some(code.clone()),
                format!(
                    "old language=auto resolved to `{code}` from the old desktop language file; imported `{code}` preserves the old behaviour (new `auto` means Scribe detects)"
                ),
            ),
            DesktopLanguage::Invalid => (
                "auto".to_string(),
                None,
                "the old desktop language value is not a 2-3 letter code; imported language=auto (Scribe detects)"
                    .to_string(),
            ),
        };
        settings.language = imported.clone();
        let resolution = LanguageResolution {
            old,
            desktop_file: Some(desktop_file),
            resolved_code,
            imported,
            reason: reason.clone(),
        };
        return MappedField {
            outcome: FieldOutcome::Mapped,
            new_key: Some("language"),
            reason: Some(reason),
            language: Some(resolution),
        };
    }

    match validate_language(&old) {
        Ok(code) => {
            settings.language = code.clone();
            let resolution = LanguageResolution {
                old,
                desktop_file: None,
                resolved_code: Some(code.clone()),
                imported: code.clone(),
                reason: "explicit old language preserved".to_string(),
            };
            MappedField {
                outcome: FieldOutcome::Imported,
                new_key: Some("language"),
                reason: Some("explicit old language preserved".to_string()),
                language: Some(resolution),
            }
        }
        Err(reason) => MappedField {
            outcome: FieldOutcome::Skipped,
            new_key: None,
            reason: Some(reason),
            language: Some(LanguageResolution {
                old,
                desktop_file: None,
                resolved_code: None,
                imported: "auto".to_string(),
                reason: "invalid old language skipped; the new default `auto` applies".to_string(),
            }),
        },
    }
}

enum DesktopLanguage {
    Missing,
    Unreadable,
    Empty,
    English,
    Code(String),
    Invalid,
}

fn resolve_desktop_language(path: &Path) -> DesktopLanguage {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DesktopLanguage::Missing;
        }
        Err(_) => return DesktopLanguage::Unreadable,
    };
    let code = raw.lines().next().unwrap_or("").trim();
    if code.is_empty() {
        return DesktopLanguage::Empty;
    }
    let base = code
        .split(['-', '_'])
        .next()
        .unwrap_or(code)
        .to_ascii_lowercase();
    if base == "en" {
        return DesktopLanguage::English;
    }
    if (2..=3).contains(&base.len()) && base.chars().all(|ch| ch.is_ascii_alphabetic()) {
        DesktopLanguage::Code(base)
    } else {
        DesktopLanguage::Invalid
    }
}

/// Resolve and store the old key without ever recording its value.
fn import_key(paths: &Paths, env: &Env, old_key_file: Option<PathBuf>, confirm: bool) -> KeyImport {
    if let Some(value) = env.get(ENV_KEY)
        && ApiKey::new(value).is_some()
    {
        return KeyImport {
            outcome: KeyImportOutcome::FoundInEnv,
            source: Some(format!("{ENV_KEY} (environment)")),
            written: false,
            path: None,
            reason: Some("the environment key wins; no key file was written".to_string()),
        };
    }

    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    if let Some(path) = old_key_file {
        candidates.push((format!("old config key_file ({})", path.display()), path));
    }
    candidates.push((
        format!("old key file ({})", paths.old.key_file.display()),
        paths.old.key_file.clone(),
    ));
    candidates.push((
        format!("legacy key file ({})", paths.old.legacy_key_file.display()),
        paths.old.legacy_key_file.clone(),
    ));

    let mut notes: Vec<String> = Vec::new();
    for (source, path) in candidates {
        match key::read_key(&path) {
            Ok(Some(key)) => {
                if paths.key_file.exists() && !confirm {
                    return KeyImport {
                        outcome: KeyImportOutcome::SkippedExisting,
                        source: Some(source),
                        written: false,
                        path: Some(paths.key_file.display().to_string()),
                        reason: Some(
                            "a new key file already exists; pass explicit confirmation to replace it"
                                .to_string(),
                        ),
                    };
                }
                return match key::store(paths, key.expose()) {
                    Ok(()) => {
                        let reason = if notes.is_empty() {
                            None
                        } else {
                            Some(notes.join("; "))
                        };
                        KeyImport {
                            outcome: KeyImportOutcome::Imported,
                            source: Some(source),
                            written: true,
                            path: Some(paths.key_file.display().to_string()),
                            reason,
                        }
                    }
                    Err(error) => KeyImport {
                        outcome: KeyImportOutcome::WriteFailed,
                        source: Some(source),
                        written: false,
                        path: Some(paths.key_file.display().to_string()),
                        reason: Some(error.to_string()),
                    },
                };
            }
            Ok(None) => {}
            Err(error) => notes.push(format!("{source} could not be read: {error}")),
        }
    }

    let mut reason = "no API key was found in the environment or the old key files".to_string();
    if !notes.is_empty() {
        reason.push_str("; ");
        reason.push_str(&notes.join("; "));
    }
    KeyImport {
        outcome: KeyImportOutcome::Missing,
        source: None,
        written: false,
        path: None,
        reason: Some(reason),
    }
}

/// Report a readable importer error without exposing a key. Used by callers
/// that surface a failed import in diagnostics.
#[derive(Debug, Error)]
pub enum ImportError {
    #[error("{0}")]
    Report(String),
}

/// Serialize an outcome's report (for the UI/CLI); never includes a key.
pub fn report_json(outcome: &ImportOutcome) -> String {
    outcome.report.to_json_pretty()
}

#[cfg(test)]
mod tests {
    use super::line_column;

    #[test]
    fn line_column_refuses_a_byte_inside_a_multibyte_character() {
        // "ağ" is a (1 byte) + ğ (2 bytes); offset 2 is inside ğ.
        assert_eq!(line_column("ağ", 3), Some((1, 3)));
        assert_eq!(line_column("ağ", 2), None);
        assert_eq!(line_column("ağ", 99), Some((1, 3)));
        assert_eq!(line_column("a\nbğ", 4), None);
        assert_eq!(line_column("a\nbğ", 5), Some((2, 3)));
    }
}
