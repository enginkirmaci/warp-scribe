//! T10: settings schema v1, clamps, private atomic writes and the API-key
//! store. Ported from omarchy-scribe's config/settings/key/paths tests (MIT).

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use warp_scribe_core::key::{self, ApiKey, KeySource, load as load_key};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::settings::{
    self, BatchNumbersFormat, Changes, DEFAULT_SHORTCUT, DictationMode, InjectMode, Settings,
    SettingsError, WindowBox,
};

fn temp_home() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_home(dir.path());
    (dir, paths)
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn changes(pairs: &[(&str, &str)]) -> Changes {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn write_settings(paths: &Paths, text: &str) {
    fs::create_dir_all(&paths.config_dir).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&paths.config_dir, fs::Permissions::from_mode(0o700)).unwrap();
    #[cfg(windows)]
    warp_scribe_core::windows_support::apply_owner_only_acl(&paths.config_dir, true).unwrap();
    fs::write(&paths.settings_file, text).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&paths.settings_file, fs::Permissions::from_mode(0o600)).unwrap();
    #[cfg(windows)]
    warp_scribe_core::windows_support::apply_owner_only_acl(&paths.settings_file, false).unwrap();
}

// ---------------------------------------------------------------------------
// Defaults
// ---------------------------------------------------------------------------

#[test]
fn defaults_match_the_old_configuration() {
    let (_dir, paths) = temp_home();
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.model, "scribe_v3_live");
    assert_eq!(settings.language, "auto");
    assert_eq!(settings.whisper_language, "auto");
    assert_eq!(settings.commit, "turn_prediction");
    assert_eq!(settings.vad_silence_threshold_secs, 2.5);
    assert!(settings.keyterms.is_empty());
    assert!(!settings.filter_background_audio);
    assert!(!settings.multilang_mode);
    assert!(settings.secondary_languages.is_empty());
    assert_eq!(settings.keepalive_interval_ms, 0);
    assert!(settings.reconnect_context);
    assert_eq!(settings.inject, InjectMode::Auto);
    assert_eq!(settings.overlay_collapse_secs, 8);
    assert!(settings.live_preedit);
    assert!(settings.hold_live);
    assert_eq!(settings.commit_timeout_ms, 500);
    assert_eq!(settings.clipboard, settings::ClipboardMode::Keep);
    assert_eq!(settings.paste_settle_ms, 250);
    assert!(settings.show_popup);
    assert!(settings.tones);
    assert!(settings.pause_media);
    assert_eq!(settings.max_session_secs, 600);
    assert!(settings.history);
    assert_eq!(settings.history_retention_days, 30);
    assert_eq!(settings.history_retention_entries, 1000);
    assert!(settings.start_at_login);
    assert!(settings.close_to_tray);
    assert!(!settings.reduce_motion);
    assert_eq!(settings.shortcut, DEFAULT_SHORTCUT);
    assert_eq!(settings.window_box, None);
    assert_eq!(settings.dictation_mode, DictationMode::Live);
    assert!(settings.batch_no_verbatim);
    assert_eq!(settings.batch_numbers_format, BatchNumbersFormat::Digits);
    assert!(!settings.batch_tag_audio_events);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn the_saved_document_is_flat_snake_case_version_1_without_removed_keys() {
    let (_dir, paths) = temp_home();
    Settings::default().save(&paths.settings_file).unwrap();
    let text = fs::read_to_string(&paths.settings_file).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["show_popup"], true);
    assert_eq!(value["start_at_login"], true);
    assert_eq!(value["close_to_tray"], true);
    assert_eq!(value["reduce_motion"], false);
    assert_eq!(value["shortcut"], DEFAULT_SHORTCUT);
    assert!(value.get("window_box").is_some());
    assert_eq!(value["window_box"], serde_json::Value::Null);
    for absent in ["osd", "keep_audio", "key_file", "inject_mode"] {
        assert!(value.get(absent).is_none(), "{absent} must not be written");
    }
    assert!(value.get("inject").is_some());
    assert!(text.contains("\"vad_silence_threshold_secs\""));
}

// ---------------------------------------------------------------------------
// Clamps and sanitising
// ---------------------------------------------------------------------------

#[test]
fn a_typo_in_commit_falls_back_to_vad() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, r#"{"schema_version":1,"commit":"turnpredict"}"#);
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.commit, "vad");
    assert!(
        warnings.iter().any(|w| w.contains("turnpredict")),
        "{warnings:?}"
    );
}

#[test]
fn an_invalid_shortcut_falls_back_to_the_default_with_a_warning() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, r#"{"schema_version":1,"shortcut":"ctrl+shift"}"#);
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.shortcut, DEFAULT_SHORTCUT);
    assert!(
        warnings.iter().any(|warning| warning.contains("no key")),
        "{warnings:?}"
    );
}

#[test]
fn a_shortcut_is_canonicalized_and_written() {
    let (_dir, paths) = temp_home();
    write_settings(
        &paths,
        r#"{"schema_version":1,"shortcut":"Shift+Ctrl+Space"}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.shortcut, "ctrl+shift+space");
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn keyterms_are_trimmed_and_clipped_to_the_realtime_limits() {
    let (_dir, paths) = temp_home();
    let long = "x".repeat(settings::MAX_KEYTERM_CHARS + 1);
    let document = serde_json::json!({
        "schema_version": 1,
        "keyterms": ["  Omarchy  ", "", long, "Omarchy", "DeepSeek"],
    });
    write_settings(&paths, &document.to_string());
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.keyterms, vec!["Omarchy", "DeepSeek"]);
    assert!(
        warnings.iter().any(|w| w.contains("longer than")),
        "{warnings:?}"
    );
}

#[test]
fn keyterm_total_length_and_count_are_capped() {
    let (_dir, paths) = temp_home();
    let list: Vec<String> = (0..30)
        .map(|index| format!("\"{}{index:02}\"", "a".repeat(48)))
        .collect();
    write_settings(
        &paths,
        &format!(r#"{{"schema_version":1,"keyterms":[{}]}}"#, list.join(",")),
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    let total: usize = settings
        .keyterms
        .iter()
        .map(|term| term.chars().count())
        .sum();
    assert!(total <= settings::MAX_KEYTERM_TOTAL_CHARS);
    assert!(settings.keyterms.len() < 30);
    assert!(
        warnings.iter().any(|w| w.contains("realtime limit")),
        "{warnings:?}"
    );
}

#[test]
fn secondary_languages_are_normalized_and_keepalive_is_range_checked() {
    let (_dir, paths) = temp_home();
    write_settings(
        &paths,
        r#"{"schema_version":1,"secondary_languages":["EN","de","turkce","en"],"keepalive_interval_ms":42}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.secondary_languages, vec!["en", "de"]);
    assert_eq!(settings.keepalive_interval_ms, 0);
    assert!(
        warnings.iter().any(|w| w.contains("turkce")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("keepalive_interval_ms")),
        "{warnings:?}"
    );
}

#[test]
fn the_silence_threshold_is_clamped_to_the_server_range() {
    let (_dir, paths) = temp_home();
    write_settings(
        &paths,
        r#"{"schema_version":1,"vad_silence_threshold_secs":10.0}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.vad_silence_threshold_secs, settings::MAX_VAD_SECS);
    assert!(warnings.iter().any(|w| w.contains("3")), "{warnings:?}");

    write_settings(
        &paths,
        r#"{"schema_version":1,"vad_silence_threshold_secs":0.0}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.vad_silence_threshold_secs, settings::MIN_VAD_SECS);
    assert!(warnings.iter().any(|w| w.contains("0.192")), "{warnings:?}");
}

#[test]
fn timeouts_and_retention_are_clamped_like_the_old_config() {
    let (_dir, paths) = temp_home();
    write_settings(
        &paths,
        r#"{"schema_version":1,"commit_timeout_ms":20,"history_retention_days":0,"history_retention_entries":0,"max_session_secs":0,"overlay_collapse_secs":1}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.commit_timeout_ms, 100);
    assert_eq!(settings.history_retention_days, 30);
    assert_eq!(settings.history_retention_entries, 1000);
    assert_eq!(settings.max_session_secs, 600);
    assert_eq!(
        settings.overlay_collapse_secs,
        settings::MIN_OVERLAY_COLLAPSE_SECS
    );
    for needle in [
        "commit_timeout_ms",
        "history_retention_days",
        "history_retention_entries",
        "max_session_secs",
        "overlay_collapse_secs",
    ] {
        assert!(
            warnings.iter().any(|w| w.contains(needle)),
            "missing warning for {needle}: {warnings:?}"
        );
    }

    write_settings(
        &paths,
        r#"{"schema_version":1,"commit_timeout_ms":99999,"history_retention_days":99999,"history_retention_entries":99999999,"overlay_collapse_secs":99999}"#,
    );
    let (settings, _) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.commit_timeout_ms, 5000);
    assert_eq!(settings.history_retention_days, 30);
    assert_eq!(settings.history_retention_entries, 1000);
    assert_eq!(
        settings.overlay_collapse_secs,
        settings::MAX_OVERLAY_COLLAPSE_SECS
    );
}

#[test]
#[cfg(unix)]
fn readable_settings_warn_about_their_mode_without_reading_a_secret() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, r#"{"schema_version":1,"inject":"deferred"}"#);
    fs::set_permissions(&paths.settings_file, fs::Permissions::from_mode(0o644)).unwrap();
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.inject, InjectMode::Deferred);
    assert!(warnings.iter().any(|w| w.contains("0600")), "{warnings:?}");
}

#[test]
fn window_boxes_are_clamped_or_dropped_by_the_suite_rules() {
    let (_dir, paths) = temp_home();
    write_settings(
        &paths,
        r#"{"schema_version":1,"window_box":{"x":0,"y":0,"w":100,"h":100}}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings.window_box, None);
    assert!(
        warnings.iter().any(|w| w.contains("window_box")),
        "{warnings:?}"
    );

    write_settings(
        &paths,
        r#"{"schema_version":1,"window_box":{"x":-999999,"y":999999,"w":999999,"h":999999}}"#,
    );
    let (settings, _) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(
        settings.window_box,
        Some(WindowBox {
            x: -settings::MAX_WINDOW_ORIGIN,
            y: settings::MAX_WINDOW_ORIGIN,
            w: settings::MAX_WINDOW_SIDE,
            h: settings::MAX_WINDOW_SIDE,
        })
    );

    write_settings(
        &paths,
        r#"{"schema_version":1,"window_box":{"x":10,"y":20,"w":1200,"h":800}}"#,
    );
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(
        settings.window_box,
        Some(WindowBox {
            x: 10,
            y: 20,
            w: 1200,
            h: 800
        })
    );
    assert!(warnings.is_empty(), "{warnings:?}");
}

// ---------------------------------------------------------------------------
// Unknown keys, newer schema and malformed files
// ---------------------------------------------------------------------------

#[test]
fn unknown_keys_survive_a_save() {
    let (_dir, paths) = temp_home();
    write_settings(
        &paths,
        r#"{"schema_version":1,"model":"scribe_v3_live","future_section":{"x":1},"future_flag":true}"#,
    );
    let mut settings = settings::apply_changes(
        &paths.settings_file,
        &changes(&[("show_popup", "false"), ("start_at_login", "false")]),
    )
    .unwrap();
    assert!(!settings.show_popup);
    assert!(!settings.start_at_login);
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&paths.settings_file).unwrap()).unwrap();
    assert_eq!(value["future_section"]["x"], 1);
    assert_eq!(value["future_flag"], true);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["show_popup"], false);

    // A direct save preserves them too.
    settings.reduce_motion = true;
    settings.save(&paths.settings_file).unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&paths.settings_file).unwrap()).unwrap();
    assert_eq!(value["future_section"]["x"], 1);
    assert_eq!(value["reduce_motion"], true);
}

#[test]
fn a_newer_schema_is_left_untouched_and_reported() {
    let (_dir, paths) = temp_home();
    let original = r#"{"schema_version":9,"model":"future-model","surprise":true}"#;
    write_settings(&paths, original);

    let error = Settings::load(&paths.settings_file).unwrap_err();
    assert!(matches!(
        error,
        SettingsError::Newer {
            found: 9,
            supported: 1,
            ..
        }
    ));
    assert!(error.to_string().contains("newer"), "{error}");

    let (settings, warnings, problem) = Settings::load_or_default(&paths.settings_file);
    assert_eq!(settings, Settings::default());
    assert!(warnings.is_empty());
    assert!(problem.unwrap().contains("newer"));
    assert_eq!(fs::read_to_string(&paths.settings_file).unwrap(), original);

    let save_error = Settings::default().save(&paths.settings_file).unwrap_err();
    assert!(matches!(save_error, SettingsError::Newer { .. }));
    assert_eq!(fs::read_to_string(&paths.settings_file).unwrap(), original);

    let apply_error =
        settings::apply_changes(&paths.settings_file, &changes(&[("tones", "false")])).unwrap_err();
    assert!(matches!(apply_error, SettingsError::Newer { .. }));
    assert_eq!(fs::read_to_string(&paths.settings_file).unwrap(), original);
}

#[test]
fn a_malformed_file_is_a_readable_error_and_never_crashes() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, r#"{"schema_version":1,"model":["#);
    let error = Settings::load(&paths.settings_file).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("settings.json"), "{text}");
    assert!(
        text.contains("invalid") || text.contains("expected"),
        "{text}"
    );

    let (settings, _, problem) = Settings::load_or_default(&paths.settings_file);
    assert_eq!(settings, Settings::default());
    assert!(problem.is_some());

    let error =
        settings::apply_changes(&paths.settings_file, &changes(&[("tones", "false")])).unwrap_err();
    assert!(matches!(error, SettingsError::Invalid(_)));
    assert_eq!(
        fs::read_to_string(&paths.settings_file).unwrap(),
        r#"{"schema_version":1,"model":["#
    );
}

#[test]
fn missing_file_is_defaults_and_writes_create_it_privately() {
    let (_dir, paths) = temp_home();
    let (settings, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(settings, Settings::default());
    assert!(warnings.is_empty());

    let settings = settings::apply_changes(
        &paths.settings_file,
        &changes(&[("model", "scribe_v2_realtime")]),
    )
    .unwrap();
    assert_eq!(settings.model, "scribe_v2_realtime");
    #[cfg(unix)]
    {
        assert_eq!(mode(&paths.settings_file), 0o600);
        assert_eq!(mode(&paths.config_dir), 0o700);
    }
    #[cfg(windows)]
    {
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &paths.settings_file,
            false
        ));
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &paths.config_dir,
            true
        ));
    }
    let leftovers: Vec<_> = fs::read_dir(&paths.config_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
#[cfg(unix)]
fn an_existing_wider_mode_is_tightened_on_save() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, r#"{"schema_version":1}"#);
    fs::set_permissions(&paths.settings_file, fs::Permissions::from_mode(0o644)).unwrap();
    Settings::default().save(&paths.settings_file).unwrap();
    assert_eq!(mode(&paths.settings_file), 0o600);
}

// ---------------------------------------------------------------------------
// Validation and atomic edits
// ---------------------------------------------------------------------------

#[test]
fn validation_accepts_the_documented_values() {
    for (key, raw) in [
        ("model", "scribe_v3_live"),
        ("language", "auto"),
        ("language", "tr"),
        ("whisper_language", "auto"),
        ("whisper_language", "en"),
        ("commit", "vad"),
        ("commit", "manual"),
        ("commit", "turn_prediction"),
        ("keyterms", ""),
        ("keyterms", "Omarchy, DeepSeek"),
        ("secondary_languages", "en, de"),
        ("keepalive_interval_ms", "0"),
        ("keepalive_interval_ms", "1000"),
        ("multilang_mode", "true"),
        ("vad_silence_threshold_secs", "0.192"),
        ("vad_silence_threshold_secs", "2.5"),
        ("vad_silence_threshold_secs", "3"),
        ("inject", "deferred"),
        ("inject", "clipboard"),
        ("inject", "overlay"),
        ("show_popup", "false"),
        ("tones", "TRUE"),
        ("start_at_login", "false"),
        ("close_to_tray", "false"),
        ("reduce_motion", "true"),
        ("shortcut", "Ctrl+Shift+Space"),
        ("shortcut", "f9"),
        ("commit_timeout_ms", "100"),
        ("history_retention_days", "3650"),
        ("history_retention_entries", "100000"),
        ("max_session_secs", "1"),
        ("overlay_collapse_secs", "2"),
        ("overlay_collapse_secs", "8"),
        ("overlay_collapse_secs", "120"),
        ("clipboard", "restore"),
        ("paste_settle_ms", "0"),
    ] {
        let (_dir, paths) = temp_home();
        let result = settings::apply_changes(&paths.settings_file, &changes(&[(key, raw)]));
        assert!(result.is_ok(), "{key}={raw}: {:?}", result.err());
    }
    #[cfg(not(windows))]
    {
        let (_dir, paths) = temp_home();
        let result =
            settings::apply_changes(&paths.settings_file, &changes(&[("shortcut", "right-alt")]));
        assert!(
            result.is_ok(),
            "right-alt stays valid on Linux: {:?}",
            result.err()
        );
    }
}

#[test]
fn validation_rejects_bad_values_with_a_readable_message() {
    let long = "x".repeat(settings::MAX_KEYTERM_CHARS + 1);
    for (key, raw) in [
        ("model", ""),
        ("model", "a b"),
        ("language", "turkish"),
        ("whisper_language", "turkish"),
        ("commit", "auto"),
        ("keyterms", long.as_str()),
        ("secondary_languages", "turkce"),
        (
            "secondary_languages",
            "en, de, fr, it, es, nl, sv, no, da, fi, pl",
        ),
        ("keepalive_interval_ms", "42"),
        ("keepalive_interval_ms", "soon"),
        ("multilang_mode", "yes"),
        ("vad_silence_threshold_secs", "11"),
        ("vad_silence_threshold_secs", "0"),
        ("vad_silence_threshold_secs", "-1"),
        ("vad_silence_threshold_secs", "nan"),
        ("vad_silence_threshold_secs", "soon"),
        ("inject", "sometimes"),
        ("inject", "copy"),
        ("inject", "overlays"),
        ("show_popup", "yes"),
        ("commit_timeout_ms", "20"),
        ("history_retention_days", "0"),
        ("history_retention_entries", "0"),
        ("max_session_secs", "0"),
        ("overlay_collapse_secs", "1"),
        ("overlay_collapse_secs", "121"),
        ("overlay_collapse_secs", "soon"),
        ("shortcut", "a"),
        ("shortcut", "ctrl+shift"),
        ("shortcut", "ctrl+;"),
        ("unknown_key", "1"),
        ("osd", "true"),
        ("keep_audio", "true"),
        ("key_file", "/tmp/key"),
    ] {
        let (_dir, paths) = temp_home();
        let result = settings::apply_changes(&paths.settings_file, &changes(&[(key, raw)]));
        assert!(result.is_err(), "{key}={raw} should be rejected");
    }
}

#[test]
fn a_rejected_value_leaves_the_file_byte_identical() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, r#"{"schema_version":1,"model":"scribe_v3_live"}"#);
    let before = fs::read(&paths.settings_file).unwrap();
    for (key, value) in [
        ("model", ""),
        ("language", "turkish"),
        ("whisper_language", "turkish"),
        ("commit", "auto"),
        ("vad_silence_threshold_secs", "42"),
        ("inject", "sometimes"),
        ("show_popup", "yes"),
        ("tones", "maybe"),
        ("osd", "true"),
    ] {
        let error =
            settings::apply_changes(&paths.settings_file, &changes(&[(key, value)])).unwrap_err();
        assert!(
            matches!(error, SettingsError::Invalid(_)),
            "{key}={value}: {error}"
        );
        assert_eq!(
            fs::read(&paths.settings_file).unwrap(),
            before,
            "{key}={value}"
        );
    }
}

#[test]
fn a_broken_file_is_refused_not_overwritten() {
    let (_dir, paths) = temp_home();
    write_settings(&paths, "{not json");
    let error = settings::apply_changes(&paths.settings_file, &changes(&[("show_popup", "false")]))
        .unwrap_err();
    assert!(matches!(error, SettingsError::Invalid(_)));
    assert_eq!(
        fs::read_to_string(&paths.settings_file).unwrap(),
        "{not json"
    );
}

#[test]
fn keyterms_and_languages_are_written_as_json_arrays() {
    let (_dir, paths) = temp_home();
    let settings = settings::apply_changes(
        &paths.settings_file,
        &changes(&[
            ("keyterms", "Omarchy, DeepSeek"),
            ("secondary_languages", "EN, de"),
            ("multilang_mode", "true"),
        ]),
    )
    .unwrap();
    assert_eq!(settings.keyterms, vec!["Omarchy", "DeepSeek"]);
    assert_eq!(settings.secondary_languages, vec!["en", "de"]);
    assert!(settings.multilang_mode);

    let text = fs::read_to_string(&paths.settings_file).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        value["keyterms"],
        serde_json::json!(["Omarchy", "DeepSeek"])
    );
    assert_eq!(
        value["secondary_languages"],
        serde_json::json!(["en", "de"])
    );
}

#[test]
fn language_is_normalised_and_checked() {
    let (_dir, paths) = temp_home();
    settings::apply_changes(&paths.settings_file, &changes(&[("language", "AUTO")])).unwrap();
    assert!(
        fs::read_to_string(&paths.settings_file)
            .unwrap()
            .contains("\"language\": \"auto\"")
    );
    settings::apply_changes(&paths.settings_file, &changes(&[("language", "tr")])).unwrap();
    assert!(
        fs::read_to_string(&paths.settings_file)
            .unwrap()
            .contains("\"language\": \"tr\"")
    );
}

#[test]
fn empty_changes_are_rejected() {
    let (_dir, paths) = temp_home();
    let error = settings::apply_changes(&paths.settings_file, &Changes::new()).unwrap_err();
    assert!(error.to_string().contains("no settings"), "{error}");
}

#[test]
fn snapshot_has_no_secret() {
    let settings = Settings::default();
    let snapshot = settings::SettingsSnapshot::new(&settings, Path::new("/x/settings.json"), true);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(snapshot.key_present);
    assert!(json.contains("key_present"));
    assert!(json.contains("show_popup"));
    assert!(!json.contains("sk_"));
    assert!(!json.contains("api_key"));
}

// ---------------------------------------------------------------------------
// Paths and the API-key store
// ---------------------------------------------------------------------------

#[test]
fn paths_use_the_scribe_layout_under_a_scratch_home() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new([
        ("HOME", dir.path().to_string_lossy().into_owned()),
        (
            "XDG_CONFIG_HOME",
            dir.path().join("cfg").to_string_lossy().into_owned(),
        ),
    ]);
    let paths = Paths::discover(&env).unwrap();
    assert_eq!(paths.config_dir, dir.path().join(".warp").join("scribe"));
    assert_eq!(paths.logs_dir, dir.path().join(".warp").join("logs"));
    assert_eq!(
        paths.settings_file,
        dir.path()
            .join(".warp")
            .join("scribe")
            .join("settings.json")
    );
    assert_eq!(
        paths.key_file,
        dir.path().join(".warp").join("scribe").join("api-key")
    );
    assert!(
        !paths.config_dir.starts_with(dir.path().join("cfg")),
        "XDG overrides do not move Warp Scribe's own tree"
    );
}

#[test]
fn env_key_wins_and_debug_redacts() {
    let (dir, paths) = temp_home();
    let env = Env::new([
        ("HOME", dir.path().to_string_lossy().into_owned()),
        (key::ENV_KEY, " env-key \r\n".to_string()),
    ]);
    let loaded = load_key(&paths, &env);
    assert_eq!(loaded.source, Some(KeySource::Env));
    assert_eq!(loaded.key.as_ref().unwrap().expose(), "env-key");
    let debug = format!("{loaded:?}");
    assert!(debug.contains("redacted"));
    assert!(!debug.contains("env-key"), "{debug}");
    assert!(ApiKey::new(" ").is_none());
}

#[test]
fn env_wins_over_an_existing_key_file() {
    let (dir, paths) = temp_home();
    key::store(&paths, "file-key").unwrap();
    let env = Env::new([
        ("HOME", dir.path().to_string_lossy().into_owned()),
        (key::ENV_KEY, "env-key".to_string()),
    ]);
    let loaded = load_key(&paths, &env);
    assert_eq!(loaded.source, Some(KeySource::Env));
    assert_eq!(loaded.key.unwrap().expose(), "env-key");
}

#[test]
fn the_new_key_file_is_used_and_legacy_sources_are_not() {
    let (dir, paths) = temp_home();
    let env = Env::new([("HOME", dir.path().to_string_lossy().into_owned())]);

    key::store(&paths, "  new-key  ").unwrap();
    let loaded = load_key(&paths, &env);
    assert_eq!(loaded.source, Some(KeySource::File(paths.key_file.clone())));
    assert_eq!(loaded.key.as_ref().unwrap().expose(), "new-key");
    assert!(loaded.source_line().unwrap().contains("api-key"));

    // Old-app key files are never runtime sources.
    let legacy_key = dir.path().join(".config/elevenlabs/api-key");
    let old_key = dir.path().join(".config/omarchy-scribe/api-key");
    fs::create_dir_all(legacy_key.parent().unwrap()).unwrap();
    fs::create_dir_all(old_key.parent().unwrap()).unwrap();
    fs::write(&legacy_key, "legacy\n").unwrap();
    fs::write(&old_key, "old\n").unwrap();
    fs::remove_file(&paths.key_file).unwrap();
    let loaded = load_key(&paths, &env);
    assert!(loaded.key.is_none(), "old keys are not runtime sources");
    assert!(loaded.source.is_none());
}

#[test]
fn the_key_store_is_private_and_never_prints_the_key() {
    let (_dir, paths) = temp_home();
    key::store(&paths, "super-secret-key").unwrap();
    #[cfg(unix)]
    {
        assert_eq!(mode(&paths.key_file), 0o600);
        assert_eq!(mode(&paths.config_dir), 0o700);
        assert_eq!(
            fs::read_to_string(&paths.key_file).unwrap(),
            "super-secret-key\n"
        );
    }
    #[cfg(windows)]
    {
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &paths.key_file,
            false
        ));
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &paths.config_dir,
            true
        ));
        let stored = fs::read(&paths.key_file).unwrap();
        assert!(stored.starts_with(warp_scribe_core::windows_support::SECRET_MAGIC));
        assert!(
            !stored
                .windows("super-secret-key".len())
                .any(|window| window == b"super-secret-key"),
            "the key file must never contain the plaintext key on Windows"
        );
        let env = Env::new([("HOME", "_unused_")]);
        let loaded = load_key(&paths, &env);
        assert_eq!(
            loaded.key.as_ref().unwrap().expose(),
            "super-secret-key",
            "the stored DPAPI blob must round-trip"
        );
    }
    assert_eq!(
        format!("{:?}", ApiKey::new("super-secret-key").unwrap()),
        "ApiKey(<redacted>)"
    );
    let error = key::store(&paths, "   ").unwrap_err();
    assert!(!error.to_string().contains("super-secret-key"));
}

#[test]
#[cfg(unix)]
fn readable_key_warns_without_leaking_the_value() {
    let (dir, paths) = temp_home();
    let _ = dir;
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(&paths.key_file, "secret-value\n").unwrap();
    fs::set_permissions(&paths.key_file, fs::Permissions::from_mode(0o644)).unwrap();
    let env = Env::new([("HOME", "unused")]);
    let loaded = load_key(&paths, &env);
    assert!(
        loaded.warnings.iter().any(|w| w.contains("0600")),
        "{:?}",
        loaded.warnings
    );
    let debug = format!("{loaded:?}");
    assert!(!debug.contains("secret-value"), "{debug}");
    assert!(!loaded.warnings.join(" ").contains("secret-value"));
}

#[test]
fn a_missing_key_is_not_an_error() {
    let (_dir, paths) = temp_home();
    let loaded = load_key(&paths, &Env::default());
    assert!(loaded.key.is_none());
    assert!(loaded.warnings.is_empty());
    assert!(!loaded.present());
}

#[test]
fn settings_never_contain_a_key() {
    let (_dir, paths) = temp_home();
    let settings = Settings {
        model: "scribe_v3_live".into(),
        ..Settings::default()
    };
    settings.save(&paths.settings_file).unwrap();
    let text = fs::read_to_string(&paths.settings_file).unwrap();
    assert!(!text.contains("api-key"));
    assert!(!text.contains("api_key"));
    assert!(!text.contains("ELEVENLABS"));
}

#[test]
fn validators_match_the_documented_limits() {
    let too_many_terms = vec!["a".to_string(); 101];
    assert!(settings::validate_keyterms(&too_many_terms).is_err());
    let long_term = vec!["a".repeat(51)];
    assert!(settings::validate_keyterms(&long_term).is_err());
    let too_many: Vec<String> = [
        "en", "de", "fr", "it", "es", "nl", "sv", "no", "da", "fi", "pl",
    ]
    .iter()
    .map(|code| code.to_string())
    .collect();
    assert!(settings::validate_secondary_languages(&too_many).is_err());
    assert_eq!(settings::validate_keepalive(0).unwrap(), 0);
    assert!(settings::validate_keepalive(499).is_err());
    assert!(settings::validate_keepalive(10_001).is_err());
    assert!(settings::validate_vad(0.192).is_ok());
    assert!(settings::validate_vad(3.0).is_ok());
    assert!(settings::validate_vad(0.191).is_err());
    assert!(settings::validate_commit_timeout(100).is_ok());
    assert!(settings::validate_commit_timeout(5001).is_err());
    assert!(settings::validate_retention_days(3650).is_ok());
    assert!(settings::validate_retention_days(3651).is_err());
    assert!(settings::validate_retention_entries(100_000).is_ok());
    assert!(settings::validate_retention_entries(0).is_err());
}

#[test]
fn batch_mode_settings_validate_and_round_trip() {
    let (_dir, paths) = temp_home();
    let updated = settings::apply_changes(
        &paths.settings_file,
        &changes(&[
            ("dictation_mode", "batch"),
            ("batch_no_verbatim", "false"),
            ("batch_numbers_format", "words"),
            ("batch_tag_audio_events", "true"),
        ]),
    )
    .unwrap();
    assert_eq!(updated.dictation_mode, DictationMode::Batch);
    assert!(!updated.batch_no_verbatim);
    assert_eq!(updated.batch_numbers_format, BatchNumbersFormat::Words);
    assert!(updated.batch_tag_audio_events);
    let (reloaded, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(reloaded, updated);
    assert!(warnings.is_empty(), "{warnings:?}");

    for (key, raw) in [
        ("dictation_mode", "stream"),
        ("batch_numbers_format", "roman"),
        ("batch_no_verbatim", "maybe"),
        ("batch_tag_audio_events", "maybe"),
    ] {
        let error =
            settings::apply_changes(&paths.settings_file, &changes(&[(key, raw)])).unwrap_err();
        assert!(
            matches!(error, SettingsError::Invalid(_)),
            "{key}={raw}: {error}"
        );
    }

    let defaults = Settings::default();
    assert_eq!(defaults.dictation_mode, DictationMode::Live);
    assert!(
        defaults.batch_no_verbatim,
        "filler removal is on by default"
    );
    assert_eq!(
        defaults.batch_numbers_format,
        BatchNumbersFormat::Digits,
        "digit numbers are on by default"
    );
    assert!(
        !defaults.batch_tag_audio_events,
        "audio-event tags stay off by default"
    );
}
