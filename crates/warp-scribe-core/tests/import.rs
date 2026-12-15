//! T11: the one-time read-only importer, with fixture homes, byte-identical
//! old trees and no key ever leaving the private store.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use warp_scribe_core::import::{
    self, FieldOutcome, ImportOptions, ImportReport, ImportStatus, KeyImportOutcome,
};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::settings::{self, ClipboardMode, InjectMode, Settings};

const FAKE_DEFAULT_KEY: &str = "fixture-key-default";
const FAKE_LEGACY_KEY: &str = "fixture-key-legacy";
const FAKE_CONFIGURED_KEY: &str = "fixture-key-configured";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/import")
}

fn fixture(name: &str) -> PathBuf {
    fixtures().join(name)
}

struct Fixture {
    dir: tempfile::TempDir,
    paths: Paths,
    env: Env,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_home(dir.path());
        let env = Env::new([("HOME", dir.path().to_string_lossy().into_owned())]);
        Self { dir, paths, env }
    }

    fn env_with(&self, extra: &[(&str, &str)]) -> Env {
        let mut pairs: Vec<(String, String)> = vec![(
            "HOME".to_string(),
            self.dir.path().to_string_lossy().into_owned(),
        )];
        for (key, value) in extra {
            pairs.push(((*key).to_string(), (*value).to_string()));
        }
        Env::new(pairs)
    }

    fn install_config(&self, name: &str) {
        let dest = &self.paths.old.config_file;
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixture(name), dest).unwrap();
    }

    fn install_config_text(&self, text: &str) {
        let dest = &self.paths.old.config_file;
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(dest, text).unwrap();
    }

    fn install_default_key(&self) {
        let dest = &self.paths.old.key_file;
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixture("key/default-api-key"), dest).unwrap();
    }

    fn install_legacy_key(&self) {
        let dest = &self.paths.old.legacy_key_file;
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixture("key/legacy-api-key"), dest).unwrap();
    }

    fn install_configured_key(&self, relative: &str) {
        let dest = self.paths.old.config_dir.join(relative);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixture("key/configured-api-key"), &dest).unwrap();
    }

    fn install_language_file(&self, name: &str) {
        let dest = &self.paths.old.language_file;
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(fixture(&format!("desktop/{name}/language")), dest).unwrap();
    }

    fn install_old_history_and_audio(&self) {
        let history = &self.paths.old.history_file;
        fs::create_dir_all(history.parent().unwrap()).unwrap();
        fs::write(history, r#"{"version":1,"entries":[]}"#).unwrap();
        let recordings = &self.paths.old.recordings_dir;
        fs::create_dir_all(recordings).unwrap();
        fs::write(
            recordings.join("take-1.wav"),
            b"RIFF\x00\x00\x00\x00WAVEfake-old-audio",
        )
        .unwrap();
    }

    fn old_tree(&self) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        let roots = [
            self.paths.old.config_dir.clone(),
            self.paths.old.config_home.join("elevenlabs"),
            self.paths.old.state_dir.clone(),
            self.paths.old.data_dir.clone(),
        ];
        for root in roots {
            if root.exists() {
                snapshot(&root, &root, &mut files);
            }
        }
        files
    }
}

fn snapshot(root: &Path, dir: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let key = format!("{}/{}", root.display(), relative);
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            files.insert(format!("{key}/"), b"<dir>".to_vec());
            snapshot(root, &path, files);
        } else {
            files.insert(key, fs::read(&path).unwrap_or_default());
        }
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn report_from_disk(paths: &Paths) -> ImportReport {
    serde_json::from_str(&fs::read_to_string(&paths.import_report_file).unwrap()).unwrap()
}

fn report_json(outcome: &import::ImportOutcome) -> String {
    outcome.report.to_json_pretty()
}

fn field<'a>(report: &'a ImportReport, key: &str) -> &'a import::FieldReport {
    report
        .keys
        .iter()
        .find(|entry| entry.key == key)
        .unwrap_or_else(|| panic!("report has no entry for {key}"))
}

fn assert_no_key_text(text: &str) {
    for key in [FAKE_DEFAULT_KEY, FAKE_LEGACY_KEY, FAKE_CONFIGURED_KEY] {
        assert!(!text.contains(key), "report/test output leaked a key value");
    }
}

// ---------------------------------------------------------------------------
// Full mapping, report and old-tree immutability
// ---------------------------------------------------------------------------

#[test]
fn all_old_settings_map_one_to_one_with_osd_renamed_and_removed_keys_skipped() {
    let fx = Fixture::new();
    fx.install_config("all-old-settings.toml");
    fx.install_default_key();
    fx.install_old_history_and_audio();
    let before = fx.old_tree();

    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert!(outcome.report_written);
    assert!(outcome.imported());

    // Report is private and on disk.
    assert_eq!(mode(&fx.paths.import_report_file), 0o600);
    assert_eq!(mode(&fx.paths.config_dir), 0o700);
    assert_eq!(mode(&fx.paths.settings_file), 0o600);
    let report = report_from_disk(&fx.paths);
    assert_eq!(report.status, ImportStatus::Imported);
    assert!(report.settings_written);
    assert_eq!(report.schema_version, 1);
    assert_eq!(report.keys.len(), 25, "every old key has an outcome");
    assert!(report.parser_error.is_none());

    // Mapping: direct values, osd -> show_popup, keep_audio/key_file skipped.
    let (settings, warnings) = Settings::load(&fx.paths.settings_file).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(settings.model, "scribe_v2_realtime");
    assert_eq!(settings.language, "tr");
    assert_eq!(settings.commit, "manual");
    assert_eq!(settings.vad_silence_threshold_secs, 1.5);
    assert_eq!(
        settings.keyterms,
        vec!["Warp Scribe", "ElevenLabs", "DeepSeek"]
    );
    assert!(settings.filter_background_audio);
    assert!(settings.multilang_mode);
    assert_eq!(settings.secondary_languages, vec!["en", "de", "fr"]);
    assert_eq!(settings.keepalive_interval_ms, 2500);
    assert!(!settings.reconnect_context);
    assert_eq!(settings.inject, InjectMode::Deferred);
    assert!(!settings.live_preedit);
    assert!(!settings.hold_live);
    assert_eq!(settings.commit_timeout_ms, 1200);
    assert_eq!(settings.clipboard, ClipboardMode::Restore);
    assert_eq!(settings.paste_settle_ms, 75);
    assert!(
        !settings.show_popup,
        "osd = false maps to show_popup = false"
    );
    assert!(!settings.tones);
    assert!(!settings.pause_media);
    assert_eq!(settings.max_session_secs, 120);
    assert!(!settings.history);
    assert_eq!(settings.history_retention_days, 14);
    assert_eq!(settings.history_retention_entries, 250);
    // New settings keep their defaults.
    assert!(settings.start_at_login);
    assert!(settings.close_to_tray);
    assert!(!settings.reduce_motion);
    assert_eq!(settings.window_box, None);

    let settings_text = fs::read_to_string(&fx.paths.settings_file).unwrap();
    for absent in ["\"osd\"", "\"keep_audio\"", "\"key_file\""] {
        assert!(
            !settings_text.contains(absent),
            "{absent} leaked into settings"
        );
    }

    assert_eq!(field(&report, "osd").outcome, FieldOutcome::Mapped);
    assert_eq!(field(&report, "osd").new_key.as_deref(), Some("show_popup"));
    assert_eq!(field(&report, "keep_audio").outcome, FieldOutcome::Skipped);
    assert!(
        field(&report, "keep_audio")
            .reason
            .as_deref()
            .unwrap()
            .contains("no longer kept")
    );
    assert_eq!(field(&report, "key_file").outcome, FieldOutcome::Skipped);
    assert_eq!(field(&report, "model").outcome, FieldOutcome::Imported);
    assert_eq!(field(&report, "model").new_key.as_deref(), Some("model"));
    assert_eq!(field(&report, "language").outcome, FieldOutcome::Imported);
    assert_eq!(
        field(&report, "secondary_languages").new_key.as_deref(),
        Some("secondary_languages")
    );

    // Explicit language resolution is recorded without claiming auto was used.
    let language = report.language.as_ref().unwrap();
    assert_eq!(language.old, "tr");
    assert_eq!(language.resolved_code.as_deref(), Some("tr"));
    assert_eq!(language.imported, "tr");

    // History and old audio are never imported; the notes say so.
    assert!(report.notes.old_history_present);
    assert!(!report.notes.old_history_imported);
    assert!(
        report.notes.history.contains("not imported"),
        "{}",
        report.notes.history
    );
    assert!(report.notes.old_recordings_present);
    assert!(!report.notes.old_recordings_imported);
    assert!(
        report.notes.audio.contains("not imported"),
        "{}",
        report.notes.audio
    );

    // The key was copied privately and its value is nowhere in the report.
    assert_eq!(report.key.outcome, KeyImportOutcome::Imported);
    assert!(report.key.written);
    assert!(
        report
            .key
            .source
            .as_deref()
            .unwrap()
            .contains("old key file")
    );
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_DEFAULT_KEY}\n")
    );
    assert_eq!(mode(&fx.paths.key_file), 0o600);
    let json = report.to_json_pretty();
    assert_no_key_text(&json);
    assert!(!json.contains("sk_fixture_secret"));

    // The old tree is byte-identical and no old file was added or removed.
    assert_eq!(fx.old_tree(), before);
    assert_eq!(
        fs::read(&fx.paths.old.history_file).unwrap(),
        r#"{"version":1,"entries":[]}"#.as_bytes()
    );
}

#[test]
fn osd_true_and_false_both_map_to_show_popup() {
    let fx = Fixture::new();
    fx.install_config("osd-true.toml");
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert!(settings.show_popup);
    assert_eq!(field(&outcome.report, "osd").outcome, FieldOutcome::Mapped);

    let fx = Fixture::new();
    fx.install_config("keep-audio-false.toml");
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert_eq!(
        field(&outcome.report, "keep_audio").outcome,
        FieldOutcome::Skipped
    );
    assert_eq!(
        fs::read_to_string(&fx.paths.settings_file)
            .unwrap()
            .matches("keep_audio")
            .count(),
        0
    );
}

// ---------------------------------------------------------------------------
// language = auto resolution
// ---------------------------------------------------------------------------

#[test]
fn language_auto_resolves_from_the_old_desktop_file() {
    let fx = Fixture::new();
    fx.install_config("language-auto.toml");
    fx.install_language_file("tr");
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.language, "tr");
    let language = outcome.report.language.as_ref().unwrap();
    assert_eq!(language.old, "auto");
    assert_eq!(language.resolved_code.as_deref(), Some("tr"));
    assert_eq!(language.imported, "tr");
    assert!(
        language.reason.contains("preserves the old behaviour"),
        "{}",
        language.reason
    );
    assert_eq!(
        field(&outcome.report, "language").outcome,
        FieldOutcome::Mapped
    );
    assert_eq!(
        field(&outcome.report, "language").new_key.as_deref(),
        Some("language")
    );
    assert!(
        outcome
            .report
            .keys
            .iter()
            .all(|entry| entry.key != "unknown_secret")
    );
}

#[test]
fn language_auto_with_english_keeps_auto_detection() {
    let fx = Fixture::new();
    fx.install_config("language-auto.toml");
    fx.install_language_file("en");
    let outcome = import::import(&fx.paths, &fx.env);
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.language, "auto");
    let language = outcome.report.language.as_ref().unwrap();
    assert_eq!(language.old, "auto");
    assert_eq!(language.resolved_code, None);
    assert_eq!(language.imported, "auto");
    assert!(language.reason.contains("English"), "{}", language.reason);
}

#[test]
fn language_auto_without_or_with_empty_desktop_file_keeps_auto() {
    let fx = Fixture::new();
    fx.install_config("language-auto.toml");
    let outcome = import::import(&fx.paths, &fx.env);
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.language, "auto");
    let language = outcome.report.language.as_ref().unwrap();
    assert_eq!(language.resolved_code, None);
    assert_eq!(language.imported, "auto");
    assert!(
        language.reason.contains("no old desktop language file"),
        "{}",
        language.reason
    );

    let fx = Fixture::new();
    fx.install_config("language-auto.toml");
    fx.install_language_file("empty");
    let outcome = import::import(&fx.paths, &fx.env);
    let language = outcome.report.language.as_ref().unwrap();
    assert_eq!(language.resolved_code, None);
    assert_eq!(language.imported, "auto");
    assert!(language.reason.contains("empty"), "{}", language.reason);
}

#[test]
fn language_auto_can_use_an_explicit_desktop_file_override() {
    let fx = Fixture::new();
    fx.install_config("language-auto.toml");
    let override_file = fx.dir.path().join("custom-language");
    fs::write(&override_file, "de-DE\n").unwrap();
    let env = fx.env_with(&[("OMARCHY_LANGUAGE_FILE", &override_file.to_string_lossy())]);
    let paths = Paths::discover(&env).unwrap();
    let outcome = import::import(&paths, &env);
    let (settings, _) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.language, "de");
    assert_eq!(
        outcome
            .report
            .language
            .as_ref()
            .unwrap()
            .desktop_file
            .as_deref(),
        Some(override_file.to_string_lossy().as_ref())
    );
}

// ---------------------------------------------------------------------------
// Malformed, partial, unknown and bad values
// ---------------------------------------------------------------------------

#[test]
fn a_malformed_old_config_imports_nothing_and_never_echoes_values() {
    let fx = Fixture::new();
    fx.install_config("malformed.toml");
    fx.install_default_key();
    fx.install_old_history_and_audio();
    let before = fx.old_tree();

    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::MalformedConfig);
    assert!(outcome.report_written);
    assert!(outcome.report.failed());
    assert!(!fx.paths.settings_file.exists(), "nothing is imported");
    assert!(!fx.paths.key_file.exists(), "the key is not copied either");
    assert_eq!(fx.old_tree(), before);

    let report = report_from_disk(&fx.paths);
    let parser = report.parser_error.as_deref().unwrap();
    assert!(parser.contains("invalid TOML at line"), "{parser}");
    assert!(
        !parser.contains("sk_fixture_secret_do_not_echo"),
        "{parser}"
    );
    let json = report.to_json_pretty();
    assert!(!json.contains("sk_fixture_secret_do_not_echo"));
    assert_no_key_text(&json);
    assert_eq!(report.key.outcome, KeyImportOutcome::NotChecked);
    assert_eq!(report.keys.len(), 25);
    assert!(
        report
            .keys
            .iter()
            .all(|entry| entry.outcome == FieldOutcome::Skipped)
    );
    assert!(report.notes.old_history_present);
    assert!(report.notes.audio.contains("not imported"));
}

#[test]
fn a_multibyte_malformed_config_reports_a_safe_position_and_retries_when_fixed() {
    let fx = Fixture::new();
    fx.install_config("malformed-multibyte.toml");
    fx.install_default_key();

    let first = import::import(&fx.paths, &fx.env);
    assert_eq!(first.status, ImportStatus::MalformedConfig);
    assert!(first.report_written);
    assert!(!fx.paths.settings_file.exists());
    assert!(!fx.paths.key_file.exists());
    let parser = first.report.parser_error.as_deref().unwrap();
    assert!(parser.contains("invalid TOML at line"), "{parser}");
    assert!(!parser.contains("türkçe"), "{parser}");
    assert!(!parser.contains("İstanbul"), "{parser}");
    assert!(fx.paths.import_report_file.exists());

    // A parser-error report is not a completed import: fix the old config and
    // the next default startup imports it.
    fx.install_config("partial.toml");
    let second = import::import(&fx.paths, &fx.env);
    assert_eq!(second.status, ImportStatus::Imported);
    assert!(second.report_written);
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.model, "scribe_v2_realtime");
    assert!(!settings.show_popup);
    assert_eq!(report_from_disk(&fx.paths).status, ImportStatus::Imported);

    // Now the completed report is the one-time marker.
    let report_bytes = fs::read(&fx.paths.import_report_file).unwrap();
    let third = import::import(&fx.paths, &fx.env);
    assert_eq!(third.status, ImportStatus::AlreadyImported);
    assert!(!third.report_written);
    assert_eq!(
        fs::read(&fx.paths.import_report_file).unwrap(),
        report_bytes
    );
}

#[test]
fn malformed_config_with_env_key_still_imports_nothing_and_leaks_nothing() {
    let fx = Fixture::new();
    fx.install_config("malformed.toml");
    let env = fx.env_with(&[("ELEVENLABS_API_KEY", "env-fixture-key-secret")]);
    let outcome = import::import(&fx.paths, &env);
    assert_eq!(outcome.status, ImportStatus::MalformedConfig);
    assert!(!fx.paths.key_file.exists());
    assert!(!fx.paths.settings_file.exists());
    let json = outcome.report.to_json_pretty();
    assert!(!json.contains("env-fixture-key-secret"));
}

#[test]
fn bad_values_are_skipped_and_reported_unknown_fields_not_imported() {
    let fx = Fixture::new();
    fx.install_config("unknown-and-bad.toml");
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert!(outcome.report.settings_written);

    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.model, "scribe_v3_live");
    assert_eq!(
        settings.commit, "turn_prediction",
        "bad commit kept the default"
    );
    assert_eq!(settings.vad_silence_threshold_secs, 2.5);
    assert_eq!(settings.keepalive_interval_ms, 0);
    assert!(settings.tones, "wrong-typed tones kept the default");
    assert_eq!(settings.language, "auto");
    assert!(settings.keyterms.is_empty(), "bad keyterms list skipped");
    assert!(settings.secondary_languages.is_empty());
    assert_eq!(settings.history_retention_days, 30);
    assert_eq!(settings.max_session_secs, 600);

    let report = &outcome.report;
    for key in [
        "commit",
        "vad_silence_threshold_secs",
        "keepalive_interval_ms",
        "tones",
        "language",
        "keyterms",
        "secondary_languages",
        "history_retention_days",
        "max_session_secs",
    ] {
        let entry = field(report, key);
        assert_eq!(entry.outcome, FieldOutcome::Skipped, "{key}: {entry:?}");
        assert!(entry.reason.is_some(), "{key} has no reason");
        assert!(entry.new_key.is_none());
    }
    assert!(
        field(report, "commit")
            .reason
            .as_deref()
            .unwrap()
            .contains("turnpredict")
    );
    assert_eq!(
        field(report, "mystery_field").outcome,
        FieldOutcome::Unknown
    );
    assert!(
        field(report, "mystery_field")
            .reason
            .as_deref()
            .unwrap()
            .contains("not imported")
    );
    assert_eq!(field(report, "osd").outcome, FieldOutcome::Absent);

    let report_json = report.to_json_pretty();
    assert!(!report_json.contains("value-that-must-not-import"));
    let settings_text = fs::read_to_string(&fx.paths.settings_file).unwrap();
    assert!(!settings_text.contains("mystery_field"));
    assert!(!settings_text.contains("value-that-must-not-import"));
    assert_eq!(report.language.as_ref().unwrap().imported, "auto");
}

#[test]
fn a_partial_old_config_imports_present_keys_and_marks_the_rest_absent() {
    let fx = Fixture::new();
    fx.install_config("partial.toml");
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.model, "scribe_v2_realtime");
    assert!(!settings.show_popup);
    assert_eq!(settings.commit, "turn_prediction");
    assert_eq!(settings.language, "auto");

    assert_eq!(
        field(&outcome.report, "model").outcome,
        FieldOutcome::Imported
    );
    assert_eq!(field(&outcome.report, "osd").outcome, FieldOutcome::Mapped);
    assert_eq!(
        field(&outcome.report, "commit").outcome,
        FieldOutcome::Absent
    );
    assert!(outcome.report.language.is_none());
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::Missing);
    assert_eq!(outcome.report.keys.len(), 25);
}

// ---------------------------------------------------------------------------
// Key sources
// ---------------------------------------------------------------------------

#[test]
fn a_configured_relative_key_file_is_imported() {
    let fx = Fixture::new();
    fx.install_config("keyfile-relative.toml");
    fx.install_configured_key("custom-key");
    fx.install_default_key();
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::Imported);
    assert!(
        outcome
            .report
            .key
            .source
            .as_deref()
            .unwrap()
            .contains("key_file")
    );
    assert!(
        outcome
            .report
            .key
            .source
            .as_deref()
            .unwrap()
            .contains("custom-key")
    );
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_CONFIGURED_KEY}\n")
    );
    assert_eq!(
        field(&outcome.report, "key_file").outcome,
        FieldOutcome::Skipped
    );
}

#[test]
fn a_configured_absolute_key_file_is_imported() {
    let fx = Fixture::new();
    let absolute = fx.dir.path().join("elsewhere/absolute-key");
    fs::create_dir_all(absolute.parent().unwrap()).unwrap();
    fs::copy(fixture("key/configured-api-key"), &absolute).unwrap();
    let template = fs::read_to_string(fixture("keyfile-absolute.toml")).unwrap();
    fx.install_config_text(&template.replace("@ABSOLUTE_KEY_FILE@", &absolute.to_string_lossy()));
    fx.install_default_key();
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::Imported);
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_CONFIGURED_KEY}\n")
    );
    assert_no_key_text(&outcome.report.to_json_pretty());
}

#[test]
fn legacy_key_fallback_is_used_when_the_default_old_key_is_absent() {
    let fx = Fixture::new();
    fx.install_config("partial.toml");
    fx.install_legacy_key();
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::Imported);
    assert!(
        outcome
            .report
            .key
            .source
            .as_deref()
            .unwrap()
            .contains("legacy")
    );
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_LEGACY_KEY}\n")
    );
    assert_eq!(mode(&fx.paths.key_file), 0o600);
}

#[test]
fn a_missing_configured_key_file_falls_back_to_the_old_default() {
    let fx = Fixture::new();
    fx.install_config("keyfile-missing.toml");
    fx.install_default_key();
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::Imported);
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_DEFAULT_KEY}\n")
    );
}

#[test]
fn a_missing_key_is_reported_without_aborting_settings_import() {
    let fx = Fixture::new();
    fx.install_config("partial.toml");
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert!(outcome.report.settings_written);
    assert!(fx.paths.settings_file.exists());
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::Missing);
    assert!(!outcome.report.key.written);
    assert!(!fx.paths.key_file.exists());
    assert!(
        outcome
            .report
            .key
            .reason
            .as_deref()
            .unwrap()
            .contains("no API key")
    );
    assert_no_key_text(&outcome.report.to_json_pretty());
}

#[test]
fn an_env_key_is_reported_as_found_without_copying_a_file() {
    let fx = Fixture::new();
    fx.install_config("partial.toml");
    fx.install_default_key();
    let env = fx.env_with(&[("ELEVENLABS_API_KEY", "env-fixture-key-secret")]);
    let outcome = import::import(&fx.paths, &env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert_eq!(outcome.report.key.outcome, KeyImportOutcome::FoundInEnv);
    assert!(!outcome.report.key.written);
    assert!(
        !fx.paths.key_file.exists(),
        "the environment key wins; no file copy"
    );
    let json = outcome.report.to_json_pretty();
    assert!(!json.contains("env-fixture-key-secret"));
    assert_no_key_text(&json);
}

#[test]
fn an_existing_new_key_file_is_not_overwritten_without_confirmation() {
    let fx = Fixture::new();
    fx.install_config("partial.toml");
    fx.install_default_key();
    fs::create_dir_all(&fx.paths.config_dir).unwrap();
    fs::write(&fx.paths.key_file, "existing-new-key\n").unwrap();
    fs::set_permissions(&fx.paths.key_file, fs::Permissions::from_mode(0o600)).unwrap();

    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert_eq!(
        outcome.report.key.outcome,
        KeyImportOutcome::SkippedExisting
    );
    assert!(!outcome.report.key.written);
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        "existing-new-key\n"
    );
    assert!(fx.paths.settings_file.exists());

    // Explicit confirmation replaces it with the old key.
    let confirmed = import::run(&fx.paths, &fx.env, &ImportOptions::confirmed());
    assert_eq!(confirmed.status, ImportStatus::Imported);
    assert_eq!(confirmed.report.key.outcome, KeyImportOutcome::Imported);
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_DEFAULT_KEY}\n")
    );
}

// ---------------------------------------------------------------------------
// Confirmation, one-time behaviour and empty homes
// ---------------------------------------------------------------------------

#[test]
fn existing_new_settings_require_confirmation_and_the_import_is_one_time() {
    let fx = Fixture::new();
    fx.install_config("all-old-settings.toml");
    fx.install_default_key();
    fx.install_old_history_and_audio();
    fs::create_dir_all(&fx.paths.config_dir).unwrap();
    let original_settings = r#"{"schema_version":1,"model":"custom-new-model"}"#;
    fs::write(&fx.paths.settings_file, original_settings).unwrap();
    fs::set_permissions(&fx.paths.settings_file, fs::Permissions::from_mode(0o600)).unwrap();
    let old_before = fx.old_tree();

    // No confirmation: nothing is overwritten and no report is written.
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::NeedsConfirmation);
    assert!(outcome.needs_confirmation());
    assert!(!outcome.report_written);
    assert_eq!(
        fs::read_to_string(&fx.paths.settings_file).unwrap(),
        original_settings
    );
    assert!(!fx.paths.key_file.exists());
    assert!(!fx.paths.import_report_file.exists());

    // Explicit confirmation imports settings/key and writes the report.
    let outcome = import::run(&fx.paths, &fx.env, &ImportOptions::confirmed());
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert!(outcome.report_written);
    assert!(fx.paths.import_report_file.exists());
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_DEFAULT_KEY}\n")
    );
    let (settings, _) = Settings::load(&fx.paths.settings_file).unwrap();
    assert_eq!(settings.model, "scribe_v2_realtime");
    assert_eq!(fx.old_tree(), old_before);

    // A second default run is a no-op: one-time and idempotent.
    let settings_bytes = fs::read(&fx.paths.settings_file).unwrap();
    let key_bytes = fs::read(&fx.paths.key_file).unwrap();
    let report_bytes = fs::read(&fx.paths.import_report_file).unwrap();
    let again = import::import(&fx.paths, &fx.env);
    assert_eq!(again.status, ImportStatus::AlreadyImported);
    assert!(!again.report_written);
    assert_eq!(fs::read(&fx.paths.settings_file).unwrap(), settings_bytes);
    assert_eq!(fs::read(&fx.paths.key_file).unwrap(), key_bytes);
    assert_eq!(
        fs::read(&fx.paths.import_report_file).unwrap(),
        report_bytes
    );
    assert_eq!(fx.old_tree(), old_before);
}

#[test]
fn an_empty_home_has_nothing_to_import_and_writes_nothing() {
    let fx = Fixture::new();
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::NothingToImport);
    assert!(!outcome.report_written);
    assert!(!fx.paths.config_dir.exists());
    assert!(!fx.paths.import_report_file.exists());
    assert!(!fx.paths.settings_file.exists());
}

#[test]
fn key_only_import_writes_the_key_and_report_but_no_settings() {
    let fx = Fixture::new();
    fx.install_default_key();
    let before = fx.old_tree();
    let outcome = import::import(&fx.paths, &fx.env);
    assert_eq!(outcome.status, ImportStatus::Imported);
    assert!(outcome.report_written);
    assert!(!outcome.report.settings_written);
    assert!(!fx.paths.settings_file.exists());
    assert_eq!(
        fs::read_to_string(&fx.paths.key_file).unwrap(),
        format!("{FAKE_DEFAULT_KEY}\n")
    );
    assert_eq!(fx.old_tree(), before);
    assert!(
        outcome
            .report
            .keys
            .iter()
            .all(|entry| entry.outcome == FieldOutcome::Absent)
    );
}

#[test]
fn report_json_is_a_readable_single_document_without_secrets() {
    let fx = Fixture::new();
    fx.install_config("partial.toml");
    fx.install_default_key();
    let outcome = import::import(&fx.paths, &fx.env);
    let text = report_json(&outcome);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["status"], "imported");
    assert_eq!(value["notes"]["old_history_imported"], false);
    assert_eq!(value["notes"]["old_recordings_imported"], false);
    assert_no_key_text(&text);
    assert_eq!(
        fs::read_to_string(&fx.paths.import_report_file).unwrap(),
        format!("{text}\n")
    );
    let _ = settings::SCHEMA_VERSION;
}
