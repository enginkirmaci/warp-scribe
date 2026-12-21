//! Settings shape and validation for the selectable dictation engine.

use std::collections::BTreeMap;

use warp_scribe_core::paths::Paths;
use warp_scribe_core::session::SessionConfig;
use warp_scribe_core::settings::{self, DictationMode, Engine, FIELDS, Settings};
use warp_scribe_core::whisper::{WhisperConfig, WhisperDevice, WhisperModel};

fn temp_settings() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_home(dir.path());
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    (dir, paths)
}

fn write_private(paths: &Paths, text: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&paths.config_dir, std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    #[cfg(windows)]
    warp_scribe_core::windows_support::apply_owner_only_acl(&paths.config_dir, true).unwrap();
    std::fs::write(&paths.settings_file, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&paths.settings_file, std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    #[cfg(windows)]
    warp_scribe_core::windows_support::apply_owner_only_acl(&paths.settings_file, false).unwrap();
}

#[test]
fn defaults_are_cloud_with_no_local_retry_fallback() {
    let settings = Settings::default();
    assert_eq!(settings.engine, Engine::ElevenLabs);
    assert!(!settings.fallback_to_local);
    assert_eq!(settings.language, "auto");
    assert_eq!(settings.whisper_language, "auto");
    assert_eq!(settings.active_language(), "auto");
    assert_eq!(settings.engine.as_str(), "elevenlabs");
    assert_eq!(Engine::Whisper.as_str(), "whisper");
    assert_eq!(settings.display_model(), settings.model);
    assert!(FIELDS.contains(&"engine"));
    assert!(FIELDS.contains(&"fallback_to_local"));
    assert!(FIELDS.contains(&"language"));
    assert!(FIELDS.contains(&"whisper_language"));
    assert!(FIELDS.contains(&"shortcut"));
    assert!(FIELDS.contains(&"dictation_mode"));
    assert!(FIELDS.contains(&"batch_no_verbatim"));
    assert!(FIELDS.contains(&"batch_numbers_format"));
    assert!(FIELDS.contains(&"batch_tag_audio_events"));
    assert!(FIELDS.contains(&"overlay_collapse_secs"));
    for key in [
        "whisper_model",
        "whisper_threads",
        "whisper_beam",
        "whisper_adaptive_audio_ctx",
        "whisper_device",
    ] {
        assert!(FIELDS.contains(&key), "missing setting {key}");
    }
    assert_eq!(FIELDS.len(), 40);
    assert_eq!(settings.whisper_model, WhisperModel::MediumQ8_0);
    assert_eq!(settings.whisper_threads, "auto");
    assert_eq!(settings.whisper_beam, 5);
    assert!(!settings.whisper_adaptive_audio_ctx);
    assert_eq!(settings.whisper_device, WhisperDevice::Cpu);
}

#[test]
fn whisper_and_elevenlabs_languages_are_separate_settings() {
    let (_dir, paths) = temp_settings();
    let mut changes = BTreeMap::new();
    changes.insert("language".to_string(), "tr".to_string());
    changes.insert("whisper_language".to_string(), "en".to_string());
    let updated = settings::apply_changes(&paths.settings_file, &changes).unwrap();
    assert_eq!(updated.language, "tr");
    assert_eq!(updated.whisper_language, "en");
    assert_eq!(updated.active_language(), "tr");

    let mut switch = BTreeMap::new();
    switch.insert("engine".to_string(), "whisper".to_string());
    let local = settings::apply_changes(&paths.settings_file, &switch).unwrap();
    assert_eq!(local.language, "tr");
    assert_eq!(local.whisper_language, "en");
    assert_eq!(local.active_language(), "en");

    let (loaded, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(loaded.language, "tr");
    assert_eq!(loaded.whisper_language, "en");

    let mut bad = BTreeMap::new();
    bad.insert("whisper_language".to_string(), "turkish".to_string());
    assert!(settings::apply_changes(&paths.settings_file, &bad).is_err());
    let (unchanged, _) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(unchanged.whisper_language, "en");
}

#[test]
fn provider_options_use_the_selected_engines_language() {
    use warp_scribe_core::provider::{BatchOptions, LiveOptions};

    let cloud = Settings {
        language: "tr".to_string(),
        whisper_language: "en".to_string(),
        ..Settings::default()
    };
    assert_eq!(
        LiveOptions::from_settings(&cloud).language.as_deref(),
        Some("tr")
    );
    assert_eq!(
        BatchOptions::from_settings(&cloud).language.as_deref(),
        Some("tr")
    );

    let local = Settings {
        engine: Engine::Whisper,
        ..cloud
    };
    assert_eq!(
        LiveOptions::from_settings(&local).language.as_deref(),
        Some("en")
    );
    assert_eq!(
        BatchOptions::from_settings(&local).language.as_deref(),
        Some("en")
    );
    assert_eq!(
        BatchOptions::for_retry(&local).language.as_deref(),
        Some("en")
    );
}

#[test]
fn display_model_names_the_active_engine_and_mode() {
    let local = Settings {
        engine: Engine::Whisper,
        ..Settings::default()
    };
    assert_eq!(local.display_model(), "whisper-medium");
    let cloud = Settings {
        model: "scribe_v2_realtime".to_string(),
        ..Settings::default()
    };
    assert_eq!(cloud.display_model(), "scribe_v2_realtime");
    let batch = Settings {
        dictation_mode: DictationMode::Batch,
        model: "scribe_v2_realtime".to_string(),
        ..Settings::default()
    };
    assert_eq!(batch.display_model(), "scribe_v3");
    assert_eq!(
        Settings {
            engine: Engine::Whisper,
            dictation_mode: DictationMode::Batch,
            ..Settings::default()
        }
        .display_model(),
        "whisper-medium"
    );
}

#[test]
fn settings_round_trip_engine_and_fallback_with_unknown_keys_preserved() {
    let (_dir, paths) = temp_settings();
    std::fs::write(
        &paths.settings_file,
        r#"{"schema_version":1,"engine":"elevenlabs","future_key":{"keep":true}}"#,
    )
    .unwrap();
    let mut changes = BTreeMap::new();
    changes.insert("engine".to_string(), "whisper".to_string());
    changes.insert("fallback_to_local".to_string(), "true".to_string());
    let updated = settings::apply_changes(&paths.settings_file, &changes).unwrap();
    assert_eq!(updated.engine, Engine::Whisper);
    assert!(updated.fallback_to_local);

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&paths.settings_file).unwrap()).unwrap();
    assert_eq!(saved["schema_version"], 1);
    assert_eq!(saved["engine"], "whisper");
    assert_eq!(saved["fallback_to_local"], true);
    assert_eq!(saved["future_key"]["keep"], true);

    let (loaded, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(loaded.engine, Engine::Whisper);
    assert!(loaded.fallback_to_local);
}

#[test]
fn old_settings_without_engine_default_to_cloud() {
    let (_dir, paths) = temp_settings();
    write_private(&paths, r#"{"schema_version":1,"model":"scribe_v3_live"}"#);
    let (loaded, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(loaded.engine, Engine::ElevenLabs);
    assert!(!loaded.fallback_to_local);
}

#[test]
fn invalid_engine_and_fallback_values_are_refused_without_writing() {
    let (_dir, paths) = temp_settings();
    Settings::default().save(&paths.settings_file).unwrap();
    let before = std::fs::read(&paths.settings_file).unwrap();

    for (key, value) in [
        ("engine", "small"),
        ("engine", "Whisper"),
        ("engine", ""),
        ("fallback_to_local", "yes"),
        ("fallback_to_local", "1"),
    ] {
        let mut changes = BTreeMap::new();
        changes.insert(key.to_string(), value.to_string());
        let error = settings::apply_changes(&paths.settings_file, &changes).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(key), "the refusal names {key}: {message}");
        assert_eq!(
            std::fs::read(&paths.settings_file).unwrap(),
            before,
            "a rejected edit leaves the file byte-identical"
        );
    }
    assert_eq!(settings::validate_engine("whisper").unwrap(), "whisper");
    assert_eq!(
        settings::validate_engine(" elevenlabs ").unwrap(),
        "elevenlabs"
    );
    assert!(settings::validate_engine("medium").is_err());
}

#[test]
fn engine_switch_requires_a_whole_valid_document() {
    let (_dir, paths) = temp_settings();
    let mut changes = BTreeMap::new();
    changes.insert("engine".to_string(), "whisper".to_string());
    changes.insert("vad_silence_threshold_secs".to_string(), "99".to_string());
    assert!(settings::apply_changes(&paths.settings_file, &changes).is_err());
    assert!(
        !paths.settings_file.exists(),
        "nothing is written on a refused edit"
    );
}

#[test]
fn session_config_status_model_follows_the_engine_across_live_settings() {
    let (_dir, paths) = temp_settings();
    let cloud = Settings::default();
    let mut config = SessionConfig::from_settings(&cloud, &paths);
    assert_eq!(config.model, "scribe_v3_live");
    let local = Settings {
        engine: Engine::Whisper,
        ..Settings::default()
    };
    config.apply_settings(&local);
    assert_eq!(config.model, "whisper-medium");
    let back = Settings {
        engine: Engine::ElevenLabs,
        model: "scribe_v2_realtime".to_string(),
        ..Settings::default()
    };
    config.apply_settings(&back);
    assert_eq!(config.model, "scribe_v2_realtime");
}

#[test]
fn whisper_performance_settings_validate_and_round_trip() {
    let (_dir, paths) = temp_settings();
    let mut changes = BTreeMap::new();
    changes.insert("whisper_model".to_string(), "small_q8_0".to_string());
    changes.insert("whisper_threads".to_string(), "8".to_string());
    changes.insert("whisper_beam".to_string(), "2".to_string());
    changes.insert("whisper_adaptive_audio_ctx".to_string(), "true".to_string());
    changes.insert("whisper_device".to_string(), "vulkan".to_string());
    let updated = settings::apply_changes(&paths.settings_file, &changes).unwrap();
    assert_eq!(updated.whisper_model, WhisperModel::SmallQ8_0);
    assert_eq!(updated.whisper_threads, "8");
    assert_eq!(updated.whisper_beam, 2);
    assert!(updated.whisper_adaptive_audio_ctx);
    assert_eq!(updated.whisper_device, WhisperDevice::Vulkan);

    let (loaded, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(loaded.whisper_model, WhisperModel::SmallQ8_0);
    assert_eq!(loaded.whisper_threads, "8");
    assert_eq!(loaded.whisper_beam, 2);
    assert!(loaded.whisper_adaptive_audio_ctx);
    assert_eq!(loaded.whisper_device, WhisperDevice::Vulkan);

    let config = WhisperConfig::from_settings(&loaded);
    assert_eq!(config.model, WhisperModel::SmallQ8_0);
    assert_eq!(config.threads, Some(8));
    assert_eq!(config.beam, 2);
    assert!(config.adaptive_audio_ctx);
    assert_eq!(config.device, WhisperDevice::Vulkan);

    // Canonicalisations: AUTO and padded numbers become the stored form.
    for (key, raw, canonical) in [
        ("whisper_threads", "AUTO", "auto"),
        ("whisper_threads", " 6 ", "6"),
        ("whisper_beam", "5", "5"),
        (
            "whisper_model",
            "large_v3_turbo_q5_0",
            "large_v3_turbo_q5_0",
        ),
        ("whisper_device", " cpu ", "cpu"),
    ] {
        let mut one = BTreeMap::new();
        one.insert(key.to_string(), raw.to_string());
        settings::apply_changes(&paths.settings_file, &one).unwrap();
        let (reloaded, _) = Settings::load(&paths.settings_file).unwrap();
        let seen = match key {
            "whisper_threads" => reloaded.whisper_threads.clone(),
            "whisper_beam" => reloaded.whisper_beam.to_string(),
            "whisper_model" => reloaded.whisper_model.as_str().to_string(),
            "whisper_device" => reloaded.whisper_device.as_str().to_string(),
            other => panic!("unexpected key {other}"),
        };
        assert_eq!(seen, canonical, "{key} `{raw}`");
    }

    // Out-of-range, unknown and malformed values are refused byte-for-byte.
    Settings::default().save(&paths.settings_file).unwrap();
    let before = std::fs::read(&paths.settings_file).unwrap();
    for (key, value) in [
        ("whisper_model", "tiny"),
        ("whisper_model", "Whisper Medium"),
        ("whisper_threads", "0"),
        ("whisper_threads", "17"),
        ("whisper_threads", "many"),
        ("whisper_beam", "0"),
        ("whisper_beam", "9"),
        ("whisper_beam", "five"),
        ("whisper_device", "metal"),
        ("whisper_adaptive_audio_ctx", "yes"),
    ] {
        let mut bad = BTreeMap::new();
        bad.insert(key.to_string(), value.to_string());
        let error = settings::apply_changes(&paths.settings_file, &bad).unwrap_err();
        assert!(
            error.to_string().contains(key),
            "the refusal names {key}: {error}"
        );
        assert_eq!(
            std::fs::read(&paths.settings_file).unwrap(),
            before,
            "`{key} = {value}` leaves the file byte-identical"
        );
    }
}

#[test]
fn invalid_hand_edited_threads_and_beam_sanitize_with_warnings() {
    let (_dir, paths) = temp_settings();
    write_private(
        &paths,
        r#"{"schema_version":1,"whisper_threads":"12 threads","whisper_beam":99}"#,
    );
    let (loaded, warnings) = Settings::load(&paths.settings_file).unwrap();
    assert_eq!(loaded.whisper_threads, "auto");
    assert_eq!(loaded.whisper_beam, 5);
    assert!(
        warnings.iter().any(|w| w.contains("whisper_threads")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("whisper_beam")),
        "{warnings:?}"
    );
}

#[test]
fn local_model_ids_and_display_names_follow_the_selected_model() {
    let settings = Settings {
        engine: Engine::Whisper,
        whisper_model: WhisperModel::LargeV3TurboQ5_0,
        ..Settings::default()
    };
    assert_eq!(settings.display_model(), "whisper-large-v3-turbo");
    assert!(warp_scribe_core::whisper::is_local_model_id(
        "whisper-small"
    ));
    assert!(!warp_scribe_core::whisper::is_local_model_id("scribe_v3"));
    assert_eq!(
        WhisperModel::MediumQ5_0.pin().file_name,
        "ggml-medium-q5_0.bin"
    );
    assert_eq!(WhisperModel::SmallQ8_0.pin().size, 264_464_607);
}
