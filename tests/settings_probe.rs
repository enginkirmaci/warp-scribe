//! Headless T30/T31 settings probes: real MainWindow via the lib boundary,
//! scratch HOME, fake core and fake panel services. No live network, API,
//! microphone, fcitx5/DBus, compositor or owner key is touched.

mod panel_support;

use std::sync::Arc;

use gpui::{Modifiers, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px};
use panel_support::{
    FakeCore, FakeServices, ProbeOptions, assert_stored_key, bounds_inside_viewport, click,
    fake_model_missing, fake_model_ready, field_focus, focus_and_type, get_field_value,
    main_window, open_panel_window, pump, pump_until, redraw, root_entity, scratch_environment,
    scratch_environment_with, seed_history, snapshot_of, start_probe, visual,
};
use warp_scribe::host::MainSection;
use warp_scribe::panel::ModelStatusView;
use warp_scribe::ui::settings::{
    BATCH_INJECT_NOTE, CLIPBOARD_INJECT_NOTE, CLIPBOARD_NOTE, CLOUD_BATCH_NOTE,
    CLOUD_MISSING_KEY_HINT, DICTATION_MODE_DESC, ENGINE_ROW_DESC, FALLBACK_TO_LOCAL_DESC,
    MODEL_CARD_DESC, OVERLAY_COLLAPSE_DESC, OVERLAY_INJECT_NOTE, PASTE_SETTLE_DESC, PROVIDER_NOTE,
    WHISPER_ADAPTIVE_AUDIO_CTX_DESC, WHISPER_BATCH_NOTE, WHISPER_BEAM_DESC, WHISPER_DEVICE_DESC,
    WHISPER_DEVICE_UNAVAILABLE_DESC, WHISPER_KEYTERMS_DESC, WHISPER_LANGUAGE_DESC,
    WHISPER_MODEL_DESC, WHISPER_POWER_NOTE, WHISPER_THREADS_DESC, validate_setting,
};
use warp_scribe_core::doctor::{Check, Report};
use warp_scribe_core::onboarding;
use warp_scribe_core::provider::KeyCheck;
use warp_scribe_core::session::Phase;
use warp_scribe_core::settings::{BatchNumbersFormat, DictationMode, Engine, InjectMode, Settings};
use warp_scribe_core::shortcut::Shortcut;
use warp_scribe_core::whisper::WhisperModel;

const FAKE_GOOD_KEY: &str = "probe_fake_good_key_12345";
const FAKE_BAD_KEY: &str = "probe_fake_bad_key_99999";
const FAKE_ENV_KEY: &str = "probe_fake_env_key_77777";

fn settings_probe(
    cx: &mut gpui::TestAppContext,
    settings: Settings,
) -> (
    panel_support::Probe,
    tempfile::TempDir,
    warp_scribe::host::HostEnvironment,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    onboarding::mark_complete(&environment.paths).unwrap();
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        core,
        FakeServices::default(),
        ProbeOptions {
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
            ..Default::default()
        },
    );
    (probe, home, environment)
}

fn background_settings_probe(
    cx: &mut gpui::TestAppContext,
    settings: Settings,
) -> (
    panel_support::Probe,
    tempfile::TempDir,
    warp_scribe::host::HostEnvironment,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    onboarding::mark_complete(&environment.paths).unwrap();
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        core,
        FakeServices::default(),
        ProbeOptions {
            launch: warp_scribe::host::Launch { background: true },
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
        },
    );
    (probe, home, environment)
}

fn background_settings_probe_with(
    cx: &mut gpui::TestAppContext,
    settings: Settings,
    services: FakeServices,
) -> (
    panel_support::Probe,
    tempfile::TempDir,
    warp_scribe::host::HostEnvironment,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    onboarding::mark_complete(&environment.paths).unwrap();
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        core,
        services,
        ProbeOptions {
            launch: warp_scribe::host::Launch { background: true },
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
        },
    );
    (probe, home, environment)
}

fn scroll_settings(view: &mut gpui::VisualTestContext, dy: f32) {
    let bounds = view
        .debug_bounds("scribe-settings-scroll")
        .expect("the settings scroll container draws");
    view.simulate_event(ScrollEvent {
        position: bounds.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    view.run_until_parked();
    redraw(view);
}

#[gpui_kit::gpui::test]
fn settings_general_switches_and_shared_controls_apply_live(cx: &mut gpui::TestAppContext) {
    let (probe, _home, environment) = settings_probe(cx, Settings::default());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "general"
    );
    assert!(view.debug_bounds("scribe-settings-page").is_some());
    assert!(view.debug_bounds("settings-row-start_at_login").is_some());
    assert!(view.debug_bounds("settings-row-text_size").is_some());
    assert!(view.debug_bounds("settings-row-palette").is_some());

    // The autostart entry exists for the default true; toggling the switch
    // queues the setting and the accepted snapshot applies it live.
    let entry = environment
        .paths
        .home
        .join(".config/autostart/warp-scribe.desktop");
    // Linux headless probes keep their XDG autostart entry under the injected
    // scratch root. Windows autostart is the per-user registry Run value and
    // the test host never opts into the real registry (the shipped GUI does in
    // main), so a headless Windows probe writes neither a Run value nor an XDG
    // file. The switch itself and the live settings cache are exercised below.
    #[cfg(not(windows))]
    assert!(entry.is_file(), "default start_at_login writes the entry");
    #[cfg(windows)]
    assert!(
        !entry.exists(),
        "headless Windows probe must not write an XDG autostart entry"
    );
    click(view, "switch-Start at login");
    assert_eq!(
        probe.core.settings_changes().last().cloned(),
        Some(std::collections::BTreeMap::from([(
            "start_at_login".to_string(),
            "false".to_string()
        )]))
    );
    let off = Settings {
        start_at_login: false,
        ..Settings::default()
    };
    probe.core.accept_settings(&off);
    pump(cx, Some(view));
    view.run_until_parked();
    redraw(view);
    assert!(
        !entry.exists(),
        "accepted start_at_login=false leaves no autostart entry behind"
    );
    view.update(|_, cx| {
        assert!(
            !probe
                .host
                .read_with(cx, |host, _| host.settings().start_at_login)
        );
    });

    // Close to tray, show popup and reduce motion each queue their own key.
    click(view, "switch-Close to tray");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("close_to_tray"))
            .map(String::as_str),
        Some("false")
    );
    click(view, "switch-Show popup");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("show_popup"))
            .map(String::as_str),
        Some("false")
    );
    click(view, "switch-Reduce motion");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("reduce_motion"))
            .map(String::as_str),
        Some("true")
    );
    let toggled = Settings {
        close_to_tray: false,
        show_popup: false,
        reduce_motion: true,
        ..Settings::default()
    };
    probe.core.accept_settings(&toggled);
    pump(cx, Some(view));
    redraw(view);
    view.update(|_, cx| {
        let host = probe.host.read(cx);
        assert!(!host.settings().close_to_tray);
        assert!(!host.settings().show_popup);
        assert!(host.settings().reduce_motion);
    });
    // The rejected core error renders and clears on the next success.
    probe
        .core
        .reject_settings("close_to_tray must be a boolean");
    pump(cx, Some(view));
    redraw(view);
    assert!(view.debug_bounds("settings-host-error").is_some());
}

#[gpui_kit::gpui::test]
fn settings_shortcut_capture_validates_cancels_and_resets(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment) = settings_probe(cx, Settings::default());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);

    scroll_settings(view, -600.);
    let default = Shortcut::default();
    let default_value = default.as_str();
    assert!(view.debug_bounds("settings-row-shortcut").is_some());
    assert!(view.debug_bounds("settings-shortcut-capture").is_some());
    assert!(view.debug_bounds("settings-shortcut-record").is_some());
    assert!(view.debug_bounds("settings-shortcut-reset").is_some());
    assert_eq!(
        view.read(|cx| root.read(cx).settings_shortcut_display(cx)),
        default.display()
    );

    // Record focuses the capture handler; the next combo is parsed through the
    // same canonical validator as `settings set shortcut`.
    click(view, "settings-shortcut-record");
    redraw(view);
    view.simulate_keystrokes("ctrl-shift-space");
    pump(cx, Some(view));
    redraw(view);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("shortcut"))
            .map(String::as_str),
        Some("ctrl+shift+space")
    );

    // A bare printable key is refused inline and the control keeps capturing;
    // Escape then cancels without writing another value.
    click(view, "settings-shortcut-record");
    redraw(view);
    view.simulate_keystrokes("a");
    pump(cx, Some(view));
    redraw(view);
    assert!(view.debug_bounds("settings-error-shortcut").is_some());
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("shortcut"))
            .map(String::as_str),
        Some("ctrl+shift+space")
    );
    view.simulate_keystrokes("escape");
    pump(cx, Some(view));
    redraw(view);
    assert!(view.debug_bounds("settings-error-shortcut").is_none());

    // Reset always returns to the documented default.
    click(view, "settings-shortcut-reset");
    pump(cx, Some(view));
    redraw(view);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("shortcut"))
            .map(String::as_str),
        Some(default_value.as_str())
    );
}

#[gpui_kit::gpui::test]
fn settings_dictation_validation_round_trip_and_live_apply(cx: &mut gpui::TestAppContext) {
    let seeded = Settings {
        keyterms: vec!["alpha".into(), "beta".into()],
        secondary_languages: vec!["en".into(), "de".into()],
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe(cx, seeded.clone());
    let main = open_panel_window(cx, &probe, 1200., 2200.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "dictation"
    );
    assert!(view.debug_bounds("settings-provider-note").is_some());
    assert_eq!(
        get_field_value(view, &root, "keyterms").as_deref(),
        Some("alpha, beta"),
        "comma list round-trips from the settings document"
    );
    assert_eq!(
        get_field_value(view, &root, "secondary_languages").as_deref(),
        Some("en, de")
    );

    // Invalid model is refused inline before any write; a valid model queues it.
    let model = field_focus(view, &root, "model");
    focus_and_type(view, &model, "bad/model", true);
    assert!(probe.core.settings_changes().is_empty());
    assert!(view.read(|cx| root.read(cx).settings_error_text("model").is_some()));
    assert!(view.debug_bounds("settings-error-model").is_some());
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.settings().model.clone()),
        "scribe_v3_live"
    );

    focus_and_type(view, &model, "scribe_v2_realtime", true);
    assert_eq!(
        probe.core.settings_changes().last().cloned(),
        Some(std::collections::BTreeMap::from([(
            "model".to_string(),
            "scribe_v2_realtime".to_string()
        )]))
    );
    let mut updated = seeded.clone();
    updated.model = "scribe_v2_realtime".into();
    probe.core.accept_settings(&updated);
    pump(cx, Some(view));
    redraw(view);
    assert_eq!(
        get_field_value(view, &root, "model").as_deref(),
        Some("scribe_v2_realtime")
    );
    assert!(view.read(|cx| root.read(cx).settings_error_text("model").is_none()));

    // Language range and VAD number validation.
    let changes_before = probe.core.settings_changes().len();
    let language = field_focus(view, &root, "language");
    focus_and_type(view, &language, "english", true);
    assert_eq!(probe.core.settings_changes().len(), changes_before);
    assert!(view.debug_bounds("settings-error-language").is_some());
    let vad = field_focus(view, &root, "vad_silence_threshold_secs");
    focus_and_type(view, &vad, "9.0", true);
    assert_eq!(probe.core.settings_changes().len(), changes_before);
    assert!(
        view.debug_bounds("settings-error-vad_silence_threshold_secs")
            .is_some()
    );
    focus_and_type(view, &vad, "1.25", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("vad_silence_threshold_secs"))
            .map(String::as_str),
        Some("1.25")
    );

    // Keyterms list round-trips, and a too-long term is refused inline.
    let keyterms = field_focus(view, &root, "keyterms");
    focus_and_type(view, &keyterms, "one,two,three", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("keyterms"))
            .map(String::as_str),
        Some("one,two,three")
    );
    let mut with_terms = updated.clone();
    with_terms.keyterms = vec!["one".into(), "two".into(), "three".into()];
    probe.core.accept_settings(&with_terms);
    pump(cx, Some(view));
    redraw(view);
    assert_eq!(
        get_field_value(view, &root, "keyterms").as_deref(),
        Some("one, two, three")
    );
    let changes_before = probe.core.settings_changes().len();
    let long_term = "x".repeat(51);
    focus_and_type(view, &keyterms, &long_term, true);
    assert_eq!(probe.core.settings_changes().len(), changes_before);
    assert!(view.debug_bounds("settings-error-keyterms").is_some());

    // Secondary languages validate codes and send canonical comma form.
    let secondary = field_focus(view, &root, "secondary_languages");
    focus_and_type(view, &secondary, "english", true);
    assert!(
        view.debug_bounds("settings-error-secondary_languages")
            .is_some()
    );
    focus_and_type(view, &secondary, "fr, tr", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("secondary_languages"))
            .map(String::as_str),
        Some("fr,tr")
    );

    // Numeric ranges and other switches/segmented controls.
    let keepalive = field_focus(view, &root, "keepalive_interval_ms");
    focus_and_type(view, &keepalive, "100", true);
    assert!(
        view.debug_bounds("settings-error-keepalive_interval_ms")
            .is_some()
    );
    click(view, "switch-Filter background audio");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("filter_background_audio"))
            .map(String::as_str),
        Some("true")
    );
    click(view, "settings-commit-vad");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("commit"))
            .map(String::as_str),
        Some("vad")
    );
    click(view, "switch-Multilang mode");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("multilang_mode"))
            .map(String::as_str),
        Some("true")
    );
    click(view, "switch-Reconnect context");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("reconnect_context"))
            .map(String::as_str),
        Some("false")
    );
}

#[gpui_kit::gpui::test]
fn settings_key_flow_verifies_in_memory_before_storing_and_never_reveals(
    cx: &mut gpui::TestAppContext,
) {
    let (probe, _home, environment) = settings_probe(cx, Settings::default());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);

    assert!(view.read(|cx| root.read(cx).settings_key_input_masked(cx)));
    assert!(!view.read(|cx| root.read(cx).settings_key_state().0));
    let key_focus = field_focus(view, &root, "api_key");
    focus_and_type(view, &key_focus, FAKE_GOOD_KEY, false);
    click(view, "settings-verify-save-key");
    pump_until(cx, view, |_| environment.paths.key_file.is_file());
    redraw(view);

    assert_eq!(
        probe.services.verify_calls(),
        vec![Some(FAKE_GOOD_KEY.to_string())]
    );
    // Unix stores private plaintext; Windows stores a DPAPI current-user blob
    // (never the plaintext) that must decrypt through key::load.
    assert_stored_key(
        &environment.paths,
        FAKE_GOOD_KEY,
        "the verified settings key is stored",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&environment.paths.key_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let (present, source, notice, error, busy) = view.read(|cx| root.read(cx).settings_key_state());
    assert!(present && !busy);
    assert!(error.is_none());
    assert!(
        source
            .as_deref()
            .is_some_and(|line| line.contains("api-key"))
    );
    assert!(
        notice
            .as_deref()
            .is_some_and(|line| line.contains("verified"))
    );
    for line in [source.as_deref(), notice.as_deref(), error.as_deref()]
        .into_iter()
        .flatten()
    {
        assert!(
            !line.contains(FAKE_GOOD_KEY),
            "the key must never be displayed"
        );
    }
    assert_eq!(
        get_field_value(view, &root, "api_key").as_deref(),
        Some(""),
        "the masked input is cleared after saving"
    );
    assert!(view.debug_bounds("settings-key-notice").is_some());
    assert!(view.debug_bounds("settings-key-verified").is_none());

    // A refused verification must not touch the stored key and must show the
    // core's safe reason inline.
    probe.services.set_verify(KeyCheck::Refused {
        reason: "the API key was rejected by ElevenLabs".into(),
    });
    focus_and_type(view, &key_focus, FAKE_BAD_KEY, false);
    click(view, "settings-verify-save-key");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_key_state().3.is_some())
    });
    redraw(view);
    assert_stored_key(
        &environment.paths,
        FAKE_GOOD_KEY,
        "a refused key is never stored",
    );
    let (present, _source, notice, error, busy) =
        view.read(|cx| root.read(cx).settings_key_state());
    assert!(present && !busy);
    assert!(notice.is_none());
    let error = error.expect("refusal reason");
    assert!(error.contains("rejected by ElevenLabs"));
    assert!(!error.contains(FAKE_BAD_KEY));
    assert!(view.debug_bounds("settings-key-error").is_some());
    assert!(probe.services.verify_calls().last().cloned() == Some(Some(FAKE_BAD_KEY.to_string())));
}

#[gpui_kit::gpui::test]
fn settings_reports_an_env_key_without_copying_it(cx: &mut gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment_with(
        home.path(),
        "/opt/warp-scribe/bin/warp-scribe",
        &[("ELEVENLABS_API_KEY", FAKE_ENV_KEY)],
    );
    onboarding::mark_complete(&environment.paths).unwrap();
    let core = FakeCore::new();
    core.set_settings_snapshot(warp_scribe_core::settings::SettingsSnapshot::new(
        &Settings::default(),
        &environment.paths.settings_file,
        true,
    ));
    let probe = start_probe(
        cx,
        core,
        FakeServices::default(),
        ProbeOptions {
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
            ..Default::default()
        },
    );
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    let (present, source, _notice, _error, _busy) =
        view.read(|cx| root.read(cx).settings_key_state());
    assert!(present, "the env key is reported as present");
    assert!(
        source
            .as_deref()
            .is_some_and(|line| line.contains("environment"))
    );
    assert!(
        !environment.paths.key_file.exists(),
        "reporting an env key never copies it into the key file"
    );
    click(view, "settings-verify-current-key");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_key_state().2.is_some())
    });
    redraw(view);
    assert_eq!(probe.services.verify_calls(), vec![None]);
    assert!(!environment.paths.key_file.exists());
    let (_present, _source, notice, error, _busy) =
        view.read(|cx| root.read(cx).settings_key_state());
    assert!(error.is_none());
    let notice = notice.expect("verified notice");
    assert!(notice.contains("verified"));
    assert!(!notice.contains(FAKE_ENV_KEY));
}

#[gpui_kit::gpui::test]
fn settings_mid_take_only_keyterms_is_accepted(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment) = settings_probe(cx, Settings::default());
    probe.core.set_phase(Phase::Recording);
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump(cx, Some(view));
    redraw(view);

    click(view, "switch-Show popup");
    assert!(
        probe.core.settings_changes().is_empty(),
        "a non-keyterms change during a take never reaches the core"
    );
    assert!(view.debug_bounds("settings-refusal").is_some());
    let refusal = view
        .read(|cx| root.read(cx).settings_refusal_text())
        .expect("refusal");
    assert!(refusal.contains("only keyterms"));
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.settings().show_popup)
    );

    click(view, "settings-section-dictation");
    let keyterms = field_focus(view, &root, "keyterms");
    focus_and_type(view, &keyterms, "Kubernetes,Scribe", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("keyterms"))
            .map(String::as_str),
        Some("Kubernetes,Scribe"),
        "keyterms is accepted live mid-take"
    );
    let before = probe.core.settings_changes().len();
    let model = field_focus(view, &root, "model");
    focus_and_type(view, &model, "scribe_v2_realtime", true);
    assert_eq!(
        probe.core.settings_changes().len(),
        before,
        "the model is refused while a take runs"
    );
    assert!(
        view.read(|cx| root.read(cx).settings_refusal_text())
            .is_some()
    );
    assert!(view.read(|cx| root.read(cx).settings_error_text("model").is_some()));
    assert!(view.debug_bounds("settings-refusal").is_some());
}

#[gpui_kit::gpui::test]
fn settings_history_link_clears_and_feedback_tracks_held_players(cx: &mut gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    onboarding::mark_complete(&environment.paths).unwrap();
    let history = seed_history(&environment.paths, &["first sample", "second sample"]);
    let core = FakeCore::new();
    core.set_history(Arc::clone(&history));
    core.set_held_players(vec![
        warp_scribe::core_host::HeldPlayer {
            identity: "Spotify".into(),
            mode: "paused".into(),
        },
        warp_scribe::core_host::HeldPlayer {
            identity: "Firefox".into(),
            mode: "muted".into(),
        },
    ]);
    let probe = start_probe(
        cx,
        core,
        FakeServices::default(),
        ProbeOptions {
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
            ..Default::default()
        },
    );
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-history");
    assert!(view.debug_bounds("settings-row-history").is_some());
    assert!(
        view.debug_bounds("settings-row-history_retention_days")
            .is_some()
    );
    assert!(
        view.debug_bounds("settings-row-history_retention_entries")
            .is_some()
    );
    click(view, "switch-History");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("history"))
            .map(String::as_str),
        Some("false")
    );
    click(view, "settings-open-history");
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "history"
    );
    assert!(view.debug_bounds("scribe-history-page").is_some());
    assert!(view.debug_bounds("history-count").is_some());
    assert!(view.debug_bounds("history-clear").is_some());
    click(view, "history-clear");
    assert!(view.debug_bounds("history-clear-confirm").is_some());
    assert!(view.debug_bounds("history-clear-cancel").is_some());
    click(view, "history-clear-confirm");
    pump_until(cx, view, |_| history.lock().unwrap().is_empty());
    redraw(view);
    assert_eq!(probe.core.history_clear_calls(), vec![true]);
    assert!(view.debug_bounds("history-notice").is_some());
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&environment.paths.history_file).unwrap())
            .unwrap();
    assert_eq!(raw["entries"].as_array().unwrap().len(), 0);

    // Feedback lists held players, Resume reaches the core, and the state
    // updates after the host receives the released snapshot.
    click(view, "rail-settings");
    click(view, "settings-section-feedback");
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "feedback"
    );
    assert!(view.debug_bounds("feedback-held-0").is_some());
    assert!(view.debug_bounds("feedback-held-1").is_some());
    assert!(view.debug_bounds("feedback-nothing-held").is_none());
    let mut snapshot = probe.core.current_snapshot();
    snapshot.held_players = Vec::new();
    probe.core.set_snapshot(snapshot);
    pump(cx, Some(view));
    redraw(view);
    assert!(view.debug_bounds("feedback-nothing-held").is_some());
    assert!(view.debug_bounds("feedback-held-0").is_none());
    // Release happened after the snapshot update; set held again and click.
    probe
        .core
        .set_held_players(vec![warp_scribe::core_host::HeldPlayer {
            identity: "Spotify".into(),
            mode: "paused".into(),
        }]);
    pump(cx, Some(view));
    redraw(view);
    click(view, "feedback-resume");
    assert_eq!(probe.core.media_resumes(), 1);
    click(view, "switch-Tones");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("tones"))
            .map(String::as_str),
        Some("false")
    );
    click(view, "switch-Pause media");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("pause_media"))
            .map(String::as_str),
        Some("false")
    );
}

#[gpui_kit::gpui::test]
fn settings_diagnostics_renders_and_refreshes(cx: &mut gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    let settings = Settings::default();
    onboarding::mark_complete(&environment.paths).unwrap();
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let services = FakeServices::default();
    services.set_doctor(Report::new(vec![
        Check::ok("config", "settings.json is valid", "edit in the app"),
        Check::fail(
            "addon",
            "fcitx5 addon is not loaded",
            "install the addon and restart fcitx5 yourself",
        ),
    ]));
    let probe = start_probe(
        cx,
        core,
        services,
        ProbeOptions {
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
            ..Default::default()
        },
    );
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-diagnostics");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_doctor_report().is_some())
    });
    redraw(view);
    assert!(view.debug_bounds("settings-doctor-summary").is_some());
    assert!(view.debug_bounds("settings-doctor-check-config").is_some());
    assert!(view.debug_bounds("settings-doctor-check-addon").is_some());
    assert!(view.debug_bounds("settings-doctor-level-addon").is_some());
    let report = view
        .update(|_, cx| root.read(cx).settings_doctor_report())
        .expect("doctor report");
    assert_eq!(
        report.get("config").unwrap().level,
        warp_scribe_core::doctor::Level::Ok
    );
    assert_eq!(
        report.get("addon").unwrap().level,
        warp_scribe_core::doctor::Level::Fail
    );

    // Refresh picks up a new doctor report without restarting.
    probe.services.set_doctor(Report::new(vec![
        Check::ok("config", "settings.json is valid", "edit in the app"),
        Check::ok("runtime", "runtime is healthy", "none"),
    ]));
    click(view, "settings-doctor-refresh");
    pump_until(cx, view, |view| {
        view.update(|_, cx| {
            root.read(cx)
                .settings_doctor_report()
                .is_some_and(|report| report.get("runtime").is_some())
        })
    });
    redraw(view);
    assert!(view.debug_bounds("settings-doctor-check-runtime").is_some());
}

#[gpui_kit::gpui::test]
fn settings_is_usable_at_the_minimum_window_and_keyboard_navigable(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment) = background_settings_probe(cx, Settings::default());
    let main = open_panel_window(cx, &probe, 640., 480.);
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);
    assert!(view.debug_bounds("scribe-settings-page").is_some());
    let size = view.update(|window, _| window.viewport_size());
    assert_eq!(size.width, gpui::px(640.));
    assert_eq!(size.height, gpui::px(480.));
    assert!(bounds_inside_viewport(
        view,
        "settings-row-start_at_login",
        640.,
        480.
    ));
    // The page scrolls vertically at the minimum size; every row still fits
    // horizontally inside the 640 px window (no clipped controls).
    let text_size = view
        .debug_bounds("settings-row-text_size")
        .expect("text size row draws");
    assert!(text_size.right() <= gpui::px(640.));
    assert!(view.debug_bounds("scribe-settings-scroll").is_some());

    // Keyboard: a section row is focusable and Enter selects it.
    let section_focus = view
        .update(|_, cx| root.read(cx).settings_action_focus("section:dictation"))
        .expect("section focus");
    view.update(|window, cx| window.focus(&section_focus, cx));
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "dictation"
    );
    let model_row = view
        .debug_bounds("settings-row-model")
        .expect("model row draws in the scrollable detail");
    assert!(model_row.left() >= gpui::px(0.));
    assert!(
        model_row.right() <= gpui::px(640.),
        "the model row fits horizontally at the minimum window width"
    );
    assert!(view.debug_bounds("settings-field-model").is_some());

    // Keyboard: Left/Right on the segmented commit control changes the value.
    let commit_focus = view
        .update(|_, cx| root.read(cx).settings_action_focus("segment:commit"))
        .expect("commit focus");
    view.update(|window, cx| window.focus(&commit_focus, cx));
    view.simulate_keystrokes("right");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("commit"))
            .map(String::as_str),
        Some("vad")
    );

    // Keyboard: Enter on the focusable action button opens setup.
    click(view, "settings-section-general");
    let open_focus = view
        .update(|_, cx| root.read(cx).settings_action_focus("open_onboarding"))
        .expect("open onboarding focus");
    view.update(|window, cx| window.focus(&open_focus, cx));
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::Onboarding
    );
    assert!(view.debug_bounds("scribe-onboarding-page").is_some());
}

#[gpui_kit::gpui::test]
fn settings_injection_pane_fields_inert_note_validation_and_mid_take_refusal(
    cx: &mut gpui::TestAppContext,
) {
    let (probe, _home, _environment) = background_settings_probe(cx, Settings::default());
    let main = open_panel_window(cx, &probe, 1200., 1400.);
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);

    click(view, "settings-section-injection");
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "injection"
    );
    assert!(view.debug_bounds("settings-clipboard-note").is_some());
    assert!(
        view.debug_bounds("settings-row-inject").is_some()
            && view.debug_bounds("settings-row-live_preedit").is_some()
            && view.debug_bounds("settings-row-hold_live").is_some()
            && view
                .debug_bounds("settings-row-commit_timeout_ms")
                .is_some()
            && view.debug_bounds("settings-row-clipboard").is_some()
            && view.debug_bounds("settings-row-paste_settle_ms").is_some()
    );
    assert!(
        view.debug_bounds("settings-row-overlay_collapse_secs")
            .is_none(),
        "the overlay timeout row only appears when Overlay mode is selected"
    );
    // The copy is platform-specific and has to stay honest about the route the
    // production native/Wayland backend actually implements.
    #[cfg(not(windows))]
    {
        assert!(CLIPBOARD_NOTE.contains("T06 Option A"));
        assert!(CLIPBOARD_NOTE.contains("clipboard-only"));
        assert!(CLIPBOARD_NOTE.contains("guarded-paste-only"));
        assert!(CLIPBOARD_NOTE.contains("inert"));
        assert!(PASTE_SETTLE_DESC.contains("Guarded-paste-only"));
        assert!(PASTE_SETTLE_DESC.contains("inert"));
        assert!(PASTE_SETTLE_DESC.contains("not used"));
    }
    #[cfg(windows)]
    {
        assert!(CLIPBOARD_NOTE.contains("Unicode SendInput"));
        assert!(CLIPBOARD_NOTE.contains("uncommitted remainder"));
        assert!(CLIPBOARD_NOTE.contains("clipboard once"));
        assert!(CLIPBOARD_NOTE.contains("never sends a synthetic paste chord"));
        assert!(CLIPBOARD_NOTE.contains("inert"));
        assert!(CLIPBOARD_NOTE.contains("never restore or paste"));
        assert!(PASTE_SETTLE_DESC.contains("Inert on Windows"));
        assert!(PASTE_SETTLE_DESC.contains("no synthetic paste"));
        assert!(PASTE_SETTLE_DESC.contains("remainder once"));
        for linux_only in ["T06 Option A", "clipboard-only", "Wayland", "wl-copy"] {
            assert!(
                !CLIPBOARD_NOTE.contains(linux_only),
                "Windows injection copy still mentions {linux_only}"
            );
            assert!(
                !PASTE_SETTLE_DESC.contains(linux_only),
                "Windows paste-settle copy still mentions {linux_only}"
            );
        }
    }

    // Injection mode picker.
    click(view, "settings-inject-live");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("live")
    );
    click(view, "settings-inject-deferred");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("deferred")
    );
    click(view, "settings-inject-auto");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("auto")
    );
    click(view, "settings-inject-clipboard");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("clipboard")
    );
    click(view, "settings-inject-overlay");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("overlay")
    );
    // Switches.
    click(view, "switch-Live preedit");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("live_preedit"))
            .map(String::as_str),
        Some("false")
    );
    click(view, "switch-Hold live");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("hold_live"))
            .map(String::as_str),
        Some("false")
    );
    // Commit timeout validation: out of range is refused inline; a valid
    // whole number is queued.
    let before = probe.core.settings_changes().len();
    let commit_timeout = field_focus(view, &root, "commit_timeout_ms");
    focus_and_type(view, &commit_timeout, "99", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(
        view.debug_bounds("settings-error-commit_timeout_ms")
            .is_some()
    );
    focus_and_type(view, &commit_timeout, "1200", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("commit_timeout_ms"))
            .map(String::as_str),
        Some("1200")
    );
    // Clipboard policy picker and the inert paste-settle field.
    click(view, "settings-clipboard-restore");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("clipboard"))
            .map(String::as_str),
        Some("restore")
    );
    click(view, "settings-clipboard-keep");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("clipboard"))
            .map(String::as_str),
        Some("keep")
    );
    let before = probe.core.settings_changes().len();
    let paste_settle = field_focus(view, &root, "paste_settle_ms");
    focus_and_type(view, &paste_settle, "-1", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(
        view.debug_bounds("settings-error-paste_settle_ms")
            .is_some()
    );
    focus_and_type(view, &paste_settle, "0", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("paste_settle_ms"))
            .map(String::as_str),
        Some("0")
    );

    // max_session_secs lives in Dictation; retention fields in History.
    click(view, "settings-section-dictation");
    let before = probe.core.settings_changes().len();
    let max_session = field_focus(view, &root, "max_session_secs");
    focus_and_type(view, &max_session, "0", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(
        view.debug_bounds("settings-error-max_session_secs")
            .is_some()
    );
    focus_and_type(view, &max_session, "900", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("max_session_secs"))
            .map(String::as_str),
        Some("900")
    );

    click(view, "settings-section-history");
    let before = probe.core.settings_changes().len();
    let retention_days = field_focus(view, &root, "history_retention_days");
    focus_and_type(view, &retention_days, "0", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(
        view.debug_bounds("settings-error-history_retention_days")
            .is_some()
    );
    focus_and_type(view, &retention_days, "7", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("history_retention_days"))
            .map(String::as_str),
        Some("7")
    );
    let before = probe.core.settings_changes().len();
    let retention_entries = field_focus(view, &root, "history_retention_entries");
    focus_and_type(view, &retention_entries, "0", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(
        view.debug_bounds("settings-error-history_retention_entries")
            .is_some()
    );
    focus_and_type(view, &retention_entries, "250", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("history_retention_entries"))
            .map(String::as_str),
        Some("250")
    );

    // During a take every Injection control is visibly refused and nothing
    // reaches the core.
    probe.core.set_phase(Phase::Recording);
    pump(cx, Some(view));
    redraw(view);
    click(view, "settings-section-injection");
    let before = probe.core.settings_changes().len();
    click(view, "switch-Live preedit");
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(view.debug_bounds("settings-refusal").is_some());
    let refusal = view
        .read(|cx| root.read(cx).settings_refusal_text())
        .expect("mid-take refusal");
    assert!(refusal.contains("only keyterms"));
    click(view, "settings-inject-live");
    assert_eq!(probe.core.settings_changes().len(), before);
    let commit_timeout = field_focus(view, &root, "commit_timeout_ms");
    focus_and_type(view, &commit_timeout, "800", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(view.read(|cx| {
        root.read(cx)
            .settings_error_text("commit_timeout_ms")
            .is_some()
    }));
    assert!(view.debug_bounds("settings-refusal").is_some());
}

#[gpui_kit::gpui::test]
fn settings_batch_injection_adapts_inject_row_and_hides_live_only_rows(
    cx: &mut gpui::TestAppContext,
) {
    let batch = Settings {
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe(cx, batch);
    let main = open_panel_window(cx, &probe, 1200., 1600.);
    let view = visual(main, cx);
    redraw(view);

    click(view, "settings-section-injection");
    assert!(view.debug_bounds("settings-row-inject").is_some());
    assert!(view.debug_bounds("settings-batch-inject-note").is_some());
    assert!(view.debug_bounds("settings-row-live_preedit").is_none());
    assert!(view.debug_bounds("settings-row-hold_live").is_none());
    assert!(
        view.debug_bounds("settings-row-commit_timeout_ms")
            .is_some()
    );
    assert!(view.debug_bounds("settings-row-clipboard").is_some());
    assert!(view.debug_bounds("settings-row-paste_settle_ms").is_some());

    // The inject picker stays editable and writes the normal key.
    click(view, "settings-inject-live");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("live")
    );
}

#[gpui_kit::gpui::test]
fn settings_clipboard_injection_mode_hides_live_rows_and_explains_copying(
    cx: &mut gpui::TestAppContext,
) {
    let clipboard = Settings {
        inject: InjectMode::Clipboard,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe(cx, clipboard);
    let main = open_panel_window(cx, &probe, 1200., 1600.);
    let view = visual(main, cx);
    redraw(view);

    click(view, "settings-section-injection");
    assert!(view.debug_bounds("settings-row-inject").is_some());
    assert!(view.debug_bounds("settings-inject-clipboard").is_some());
    assert!(
        view.debug_bounds("settings-clipboard-inject-note")
            .is_some()
    );
    assert!(view.debug_bounds("settings-row-live_preedit").is_none());
    assert!(view.debug_bounds("settings-row-hold_live").is_none());
    assert!(view.debug_bounds("settings-batch-inject-note").is_none());
    assert!(view.debug_bounds("settings-clipboard-note").is_some());

    // The picker stays editable and can leave the mode again.
    click(view, "settings-inject-auto");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("inject"))
            .map(String::as_str),
        Some("auto")
    );
}

#[gpui_kit::gpui::test]
fn settings_overlay_injection_mode_shows_collapse_timeout_and_validates_it(
    cx: &mut gpui::TestAppContext,
) {
    let overlay = Settings {
        inject: InjectMode::Overlay,
        overlay_collapse_secs: 12,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe(cx, overlay);
    let main = open_panel_window(cx, &probe, 1200., 1700.);
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);

    assert_eq!(
        validate_setting("overlay_collapse_secs", "2"),
        Ok("2".into())
    );
    assert_eq!(
        validate_setting("overlay_collapse_secs", "120"),
        Ok("120".into())
    );
    for invalid in ["1", "121", "soon"] {
        assert!(
            validate_setting("overlay_collapse_secs", invalid).is_err(),
            "overlay_collapse_secs={invalid} must be refused"
        );
    }

    click(view, "settings-section-injection");
    assert!(view.debug_bounds("settings-inject-overlay").is_some());
    assert!(view.debug_bounds("settings-overlay-inject-note").is_some());
    assert!(
        view.debug_bounds("settings-row-overlay_collapse_secs")
            .is_some()
    );
    assert!(view.debug_bounds("settings-row-live_preedit").is_none());
    assert!(view.debug_bounds("settings-row-hold_live").is_none());
    assert!(view.debug_bounds("settings-batch-inject-note").is_none());

    let before = probe.core.settings_changes().len();
    let collapse = field_focus(view, &root, "overlay_collapse_secs");
    focus_and_type(view, &collapse, "1", true);
    assert_eq!(probe.core.settings_changes().len(), before);
    assert!(
        view.debug_bounds("settings-error-overlay_collapse_secs")
            .is_some()
    );
    focus_and_type(view, &collapse, "20", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("overlay_collapse_secs"))
            .map(String::as_str),
        Some("20")
    );
}

#[test]
fn settings_segmented_rows_do_not_leak_keys_each_render() {
    let settings = include_str!("../src/ui/settings.rs");
    let widgets = include_str!("../src/ui/widgets.rs");
    assert!(
        !settings.contains("Box::leak"),
        "settings rows must not leak segmented choice keys per render"
    );
    assert!(
        !widgets.contains("Box::leak"),
        "the segmented wrapper must own its keys instead of leaking them"
    );
}

#[test]
fn settings_dictation_copy_describes_both_engines_honestly() {
    let note = PROVIDER_NOTE.to_ascii_lowercase();
    assert!(!note.contains("one provider"));
    assert!(!note.contains("only provider"));
    assert!(
        !note.contains("stream"),
        "the provider note must not claim streaming"
    );
    assert!(note.contains("elevenlabs scribe (cloud)"));
    assert!(note.contains("whisper (local)"));
    assert!(note.contains("needs no api key"));
    assert!(note.contains("never sends dictation audio over the network"));
    assert!(note.contains("selectable pinned q8_0/q5_0 models"));
    assert!(note.contains("medium q8_0 by default"));
    assert!(note.contains("scribe_v2_realtime"));
    assert!(note.contains("scribe_v3"));
    assert!(note.contains("scribe_v2"));
    assert!(note.contains("background filter"));

    let engine = ENGINE_ROW_DESC.to_ascii_lowercase();
    assert!(engine.contains("next take"));
    assert!(engine.contains("no api key"));
    assert!(engine.contains("never sends dictation audio over the network"));

    let fallback = FALLBACK_TO_LOCAL_DESC.to_ascii_lowercase();
    assert!(fallback.contains("off by default"));
    assert!(fallback.contains("ui retry"));
    assert!(fallback.contains("retry-last"));
    assert!(fallback.contains("no mid-take switch"));
    assert!(fallback.contains("no take-start fallback"));
    assert!(fallback.contains("stays spooled"));
    assert!(fallback.contains("no automatic cloud retry"));

    let language = WHISPER_LANGUAGE_DESC.to_ascii_lowercase();
    assert!(language.contains("auto"));
    assert!(language.contains("whisper"));
    assert!(language.contains("pins"));
    assert!(language.contains("separate"));

    let keyterms = WHISPER_KEYTERMS_DESC.to_ascii_lowercase();
    assert!(keyterms.contains("initial-prompt hotwords"));
    assert!(keyterms.contains("do not incur the scribe keyterm surcharge"));
    assert!(!keyterms.contains("incurs the api's keyterm surcharge"));

    let cloud_hint = CLOUD_MISSING_KEY_HINT.to_ascii_lowercase();
    assert!(cloud_hint.contains("elevenlabs api key"));
    assert!(cloud_hint.contains("settings → general"));
    assert!(cloud_hint.contains("elevenlabs_api_key"));

    let card = MODEL_CARD_DESC.to_ascii_lowercase();
    assert!(card.contains("q8_0"));
    assert!(card.contains("no model is bundled"));
    assert!(card.contains("only when you click"));

    let mode = DICTATION_MODE_DESC.to_ascii_lowercase();
    assert!(mode.contains("live"));
    assert!(mode.contains("batch"));
    assert!(mode.contains("once after stop"));
    assert!(mode.contains("no live preview"));
    assert!(mode.contains("batch options"));

    let cloud_batch = CLOUD_BATCH_NOTE.to_ascii_lowercase();
    assert!(cloud_batch.contains("scribe_v3"));
    assert!(cloud_batch.contains("scribe_v2"));
    assert!(cloud_batch.contains("falling back"));
    assert!(cloud_batch.contains("on by default"));
    assert!(cloud_batch.contains("filler words"));

    let local_batch = WHISPER_BATCH_NOTE.to_ascii_lowercase();
    assert!(local_batch.contains("whole recording once"));
    assert!(local_batch.contains("final beam"));
    assert!(local_batch.contains("scribe-only"));
    assert!(local_batch.contains("do not apply"));

    let model = WHISPER_MODEL_DESC.to_ascii_lowercase();
    assert!(model.contains("medium q8_0"));
    assert!(model.contains("recommended"));
    assert!(model.contains("medium q5_0"));
    assert!(model.contains("small q8_0"));
    assert!(model.contains("large v3 turbo q5_0"));
    assert!(model.contains("downloads separately"));

    let threads = WHISPER_THREADS_DESC.to_ascii_lowercase();
    assert!(threads.contains("recommended"));
    assert!(threads.contains("6–8"));
    assert!(threads.contains("1355u"));
    assert!(threads.contains("auto"));

    let beam = WHISPER_BEAM_DESC.to_ascii_lowercase();
    assert!(beam.contains("recommended"));
    assert!(beam.contains("1–2"));
    assert!(beam.contains("beam 1"));

    let adaptive = WHISPER_ADAPTIVE_AUDIO_CTX_DESC.to_ascii_lowercase();
    assert!(adaptive.contains("recommended"));
    assert!(adaptive.contains("30-second"));
    assert!(adaptive.contains("30 seconds"));

    let device = WHISPER_DEVICE_DESC.to_ascii_lowercase();
    assert!(device.contains("cpu"));
    assert!(device.contains("vulkan"));
    assert!(device.contains("integrated"));
    assert!(device.contains("falls back to cpu"));

    let unavailable = WHISPER_DEVICE_UNAVAILABLE_DESC.to_ascii_lowercase();
    assert!(unavailable.contains("no vulkan backend"));
    assert!(unavailable.contains("--features vulkan"));
    assert!(unavailable.contains("falls back to cpu"));

    let power = WHISPER_POWER_NOTE.to_ascii_lowercase();
    assert!(power.contains("plugged in"));
    assert!(power.contains("performance"));
    assert!(power.contains("never changes os power settings"));

    let inject_batch = BATCH_INJECT_NOTE.to_ascii_lowercase();
    assert!(inject_batch.contains("live mode only"));
    assert!(inject_batch.contains("once at stop"));

    let clipboard_mode = CLIPBOARD_INJECT_NOTE.to_ascii_lowercase();
    assert!(clipboard_mode.contains("never types or pastes"));
    assert!(clipboard_mode.contains("copies"));
    assert!(clipboard_mode.contains("sendinput"));
    assert!(clipboard_mode.contains("once at stop"));

    let overlay_mode = OVERLAY_INJECT_NOTE.to_ascii_lowercase();
    assert!(overlay_mode.contains("never types or pastes"));
    assert!(overlay_mode.contains("auto-copies"));
    assert!(overlay_mode.contains("copy"));
    assert!(overlay_mode.contains("new dictation"));
    assert!(overlay_mode.contains("microphone"));
    assert!(overlay_mode.contains("hover"));
    let collapse = OVERLAY_COLLAPSE_DESC.to_ascii_lowercase();
    assert!(collapse.contains("2–120"));
    assert!(collapse.contains("microphone"));
    assert!(collapse.contains("new take"));

    let source = include_str!("../src/ui/settings.rs");
    assert!(
        !source.contains("One provider:"),
        "the old single-provider copy must be gone"
    );
}

#[gpui_kit::gpui::test]
fn settings_dictation_engine_switches_rows_and_fetches_status(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment) = background_settings_probe(cx, Settings::default());
    let main = open_panel_window(cx, &probe, 1200., 2200.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "dictation"
    );
    assert!(view.debug_bounds("settings-row-engine").is_some());
    assert!(view.debug_bounds("settings-engine-segmented").is_some());
    assert!(view.debug_bounds("settings-engine-elevenlabs").is_some());
    assert!(view.debug_bounds("settings-engine-whisper").is_some());
    assert!(view.debug_bounds("settings-provider-note").is_some());
    for selector in [
        "settings-row-model",
        "settings-row-language",
        "settings-row-commit",
        "settings-row-vad_silence_threshold_secs",
        "settings-row-keyterms",
        "settings-row-secondary_languages",
        "settings-row-filter_background_audio",
        "settings-row-multilang_mode",
        "settings-row-keepalive_interval_ms",
        "settings-row-reconnect_context",
        "settings-row-max_session_secs",
        "settings-row-fallback_to_local",
    ] {
        assert!(
            view.debug_bounds(selector).is_some(),
            "{selector} should show while the cloud engine is selected"
        );
    }
    assert!(view.debug_bounds("settings-model-card").is_none());
    assert!(view.debug_bounds("settings-missing-requirement").is_some());
    let status_calls_before = probe.services.model_status_calls();

    // Selecting local writes `engine`, then the accepted snapshot switches the
    // rows and triggers a fresh off-foreground model status read.
    click(view, "settings-engine-whisper");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("engine"))
            .map(String::as_str),
        Some("whisper")
    );
    let local = Settings {
        engine: Engine::Whisper,
        ..Settings::default()
    };
    probe.core.accept_settings(&local);
    pump(cx, Some(view));
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().0.is_some())
    });
    redraw(view);

    for selector in [
        "settings-row-model",
        "settings-row-commit",
        "settings-row-vad_silence_threshold_secs",
        "settings-row-secondary_languages",
        "settings-row-filter_background_audio",
        "settings-row-multilang_mode",
        "settings-row-keepalive_interval_ms",
        "settings-row-reconnect_context",
        "settings-row-fallback_to_local",
    ] {
        assert!(
            view.debug_bounds(selector).is_none(),
            "{selector} must hide while the local engine is selected"
        );
    }
    for selector in [
        "settings-row-engine",
        "settings-engine-segmented",
        "settings-model-card",
        "settings-model-status",
        "settings-row-whisper_language",
        "settings-row-keyterms",
        "settings-row-max_session_secs",
    ] {
        assert!(
            view.debug_bounds(selector).is_some(),
            "{selector} should show while the local engine is selected"
        );
    }
    assert!(
        probe.services.model_status_calls() > status_calls_before,
        "switching to the local engine refreshes the model status through PanelServices"
    );
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_card_state().0),
        Some(fake_model_missing())
    );
}

#[gpui_kit::gpui::test]
fn settings_selecting_whisper_writes_engine_through_apply_settings(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment) = background_settings_probe(cx, Settings::default());
    let main = open_panel_window(cx, &probe, 1200., 1200.);
    let view = visual(main, cx);
    click(view, "settings-section-dictation");
    click(view, "settings-engine-whisper");
    assert_eq!(
        probe.core.settings_changes(),
        vec![std::collections::BTreeMap::from([(
            "engine".to_string(),
            "whisper".to_string()
        )])],
        "the engine selection goes through the normal settings apply path"
    );
    assert_eq!(
        probe.services.download_calls(),
        0,
        "selecting the local engine never starts a download"
    );
}

#[gpui_kit::gpui::test]
fn settings_local_language_is_separate_from_the_elevenlabs_language(cx: &mut gpui::TestAppContext) {
    let local = Settings {
        engine: Engine::Whisper,
        language: "tr".to_string(),
        whisper_language: "en".to_string(),
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe(cx, local.clone());
    let main = open_panel_window(cx, &probe, 1200., 1600.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    redraw(view);
    assert!(view.debug_bounds("settings-row-language").is_none());
    assert!(
        view.debug_bounds("settings-row-whisper_language").is_some(),
        "local mode shows the Whisper language row"
    );
    assert_eq!(
        get_field_value(view, &root, "whisper_language").as_deref(),
        Some("en")
    );

    let field = field_focus(view, &root, "whisper_language");
    focus_and_type(view, &field, "english", true);
    assert!(
        view.debug_bounds("settings-error-whisper_language")
            .is_some()
    );
    focus_and_type(view, &field, "de", true);
    assert_eq!(
        probe.core.settings_changes().last().cloned(),
        Some(std::collections::BTreeMap::from([(
            "whisper_language".to_string(),
            "de".to_string()
        )]))
    );
    let mut updated = local.clone();
    updated.whisper_language = "de".to_string();
    probe.core.accept_settings(&updated);
    pump(cx, Some(view));
    redraw(view);
    assert_eq!(
        get_field_value(view, &root, "whisper_language").as_deref(),
        Some("de")
    );
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.settings().language.clone()),
        "tr",
        "editing the Whisper language never changes the ElevenLabs language"
    );
}

#[test]
fn settings_engine_and_fallback_validation() {
    assert_eq!(
        validate_setting("engine", "whisper"),
        Ok("whisper".to_string())
    );
    assert_eq!(
        validate_setting("engine", " elevenlabs "),
        Ok("elevenlabs".to_string())
    );
    let invalid = validate_setting("engine", "cloud").expect_err("unknown engine is refused");
    assert!(invalid.contains("elevenlabs"));
    assert!(invalid.contains("whisper"));
    assert!(invalid.contains("cloud"));

    assert_eq!(
        validate_setting("fallback_to_local", "true"),
        Ok("true".to_string())
    );
    assert_eq!(
        validate_setting("whisper_language", " en "),
        Ok("en".to_string())
    );
    let invalid = validate_setting("whisper_language", "english").expect_err("bad language");
    assert!(invalid.contains("language"), "{invalid}");
    assert_eq!(
        validate_setting("fallback_to_local", " FALSE "),
        Ok("false".to_string())
    );
    let invalid = validate_setting("fallback_to_local", "yes")
        .expect_err("fallback_to_local only accepts booleans");
    assert!(invalid.contains("true"));
    assert!(invalid.contains("false"));
}

#[test]
fn settings_batch_validation() {
    assert_eq!(
        validate_setting("dictation_mode", "batch"),
        Ok("batch".to_string())
    );
    assert_eq!(
        validate_setting("dictation_mode", " live "),
        Ok("live".to_string())
    );
    let invalid = validate_setting("dictation_mode", "stream")
        .expect_err("dictation_mode only accepts live or batch");
    assert!(invalid.contains("live"));
    assert!(invalid.contains("batch"));
    assert!(invalid.contains("stream"));

    assert_eq!(
        validate_setting("batch_numbers_format", "words"),
        Ok("words".to_string())
    );
    assert_eq!(
        validate_setting("batch_numbers_format", " digits "),
        Ok("digits".to_string())
    );
    let invalid = validate_setting("batch_numbers_format", "roman")
        .expect_err("batch_numbers_format only accepts digits or words");
    assert!(invalid.contains("digits"));
    assert!(invalid.contains("words"));
    assert!(invalid.contains("roman"));

    for key in ["batch_no_verbatim", "batch_tag_audio_events"] {
        assert_eq!(validate_setting(key, "true"), Ok("true".to_string()));
        assert_eq!(validate_setting(key, " FALSE "), Ok("false".to_string()));
        let invalid = validate_setting(key, "yes").expect_err("only booleans are accepted");
        assert!(invalid.contains("true"));
        assert!(invalid.contains("false"));
    }
}

#[gpui_kit::gpui::test]
fn settings_dictation_batch_mode_switches_rows_and_writes_batch_options(
    cx: &mut gpui::TestAppContext,
) {
    let (probe, _home, _environment) = background_settings_probe(cx, Settings::default());
    let main = open_panel_window(cx, &probe, 1200., 2600.);
    let view = visual(main, cx);

    click(view, "settings-section-dictation");
    assert!(view.debug_bounds("settings-row-dictation_mode").is_some());
    assert!(
        view.debug_bounds("settings-dictation_mode-segmented")
            .is_some()
    );
    assert!(view.debug_bounds("settings-dictation_mode-live").is_some());
    assert!(view.debug_bounds("settings-dictation_mode-batch").is_some());
    assert!(view.debug_bounds("settings-batch-note").is_none());
    assert!(
        view.debug_bounds("settings-row-batch_no_verbatim")
            .is_none()
    );

    // Batch is written through the normal settings apply path.
    click(view, "settings-dictation_mode-batch");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("dictation_mode"))
            .map(String::as_str),
        Some("batch")
    );
    let batch = Settings {
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    probe.core.accept_settings(&batch);
    pump(cx, Some(view));
    redraw(view);

    assert!(view.debug_bounds("settings-batch-note").is_some());
    for selector in [
        "settings-row-language",
        "settings-row-batch_no_verbatim",
        "settings-row-batch_numbers_format",
        "settings-batch_numbers_format-segmented",
        "settings-batch_numbers_format-digits",
        "settings-batch_numbers_format-words",
        "settings-row-batch_tag_audio_events",
        "settings-row-keyterms",
        "settings-row-fallback_to_local",
        "settings-row-max_session_secs",
    ] {
        assert!(
            view.debug_bounds(selector).is_some(),
            "{selector} should show for cloud batch mode"
        );
    }
    for selector in [
        "settings-row-model",
        "settings-row-commit",
        "settings-row-vad_silence_threshold_secs",
        "settings-row-secondary_languages",
        "settings-row-filter_background_audio",
        "settings-row-multilang_mode",
        "settings-row-keepalive_interval_ms",
        "settings-row-reconnect_context",
    ] {
        assert!(
            view.debug_bounds(selector).is_none(),
            "{selector} must hide in cloud batch mode"
        );
    }
    assert!(view.debug_bounds("settings-batch-local-note").is_none());

    // The batch options use their own switch labels and write the four new keys.
    click(view, "switch-Remove filler words");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("batch_no_verbatim"))
            .map(String::as_str),
        Some("false"),
        "Remove filler words starts on by default"
    );
    click(view, "settings-batch_numbers_format-words");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("batch_numbers_format"))
            .map(String::as_str),
        Some("words")
    );
    click(view, "switch-Tag audio events");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("batch_tag_audio_events"))
            .map(String::as_str),
        Some("true"),
        "Tag audio events starts off by default"
    );

    // Switching back to Live restores the live-only rows and hides batch options.
    click(view, "settings-dictation_mode-live");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("dictation_mode"))
            .map(String::as_str),
        Some("live")
    );
    probe.core.accept_settings(&Settings::default());
    pump(cx, Some(view));
    redraw(view);
    assert!(view.debug_bounds("settings-batch-note").is_none());
    assert!(
        view.debug_bounds("settings-row-batch_no_verbatim")
            .is_none()
    );
    assert!(view.debug_bounds("settings-row-model").is_some());
    assert!(view.debug_bounds("settings-row-commit").is_some());
}

#[gpui_kit::gpui::test]
fn settings_local_batch_shows_its_note_and_hides_scribe_batch_options(
    cx: &mut gpui::TestAppContext,
) {
    let services = FakeServices::default();
    services.set_model_status(fake_model_missing());
    let local_batch = Settings {
        engine: Engine::Whisper,
        dictation_mode: DictationMode::Batch,
        batch_numbers_format: BatchNumbersFormat::Words,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe_with(cx, local_batch, services);
    let main = open_panel_window(cx, &probe, 1200., 2400.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().0.is_some())
    });
    redraw(view);

    assert!(view.debug_bounds("settings-batch-local-note").is_some());
    assert!(view.debug_bounds("settings-batch-note").is_none());
    for selector in [
        "settings-model-card",
        "settings-row-whisper_language",
        "settings-row-keyterms",
        "settings-row-max_session_secs",
    ] {
        assert!(
            view.debug_bounds(selector).is_some(),
            "{selector} should show for local batch mode"
        );
    }
    for selector in [
        "settings-row-batch_no_verbatim",
        "settings-row-batch_numbers_format",
        "settings-row-batch_tag_audio_events",
        "settings-row-fallback_to_local",
        "settings-row-model",
        "settings-row-commit",
    ] {
        assert!(
            view.debug_bounds(selector).is_none(),
            "{selector} must hide for local batch mode"
        );
    }
}

#[gpui_kit::gpui::test]
fn settings_local_performance_controls_exist_and_apply_tuning(cx: &mut gpui::TestAppContext) {
    let services = FakeServices::default();
    services.set_model_status(fake_model_missing());
    let local = Settings {
        engine: Engine::Whisper,
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe_with(cx, local.clone(), services);
    let main = open_panel_window(cx, &probe, 1200., 3200.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().0.is_some())
    });
    redraw(view);

    for selector in [
        "settings-row-whisper_model",
        "settings-row-whisper_threads",
        "settings-row-whisper_beam",
        "settings-row-whisper_adaptive_audio_ctx",
        "settings-row-whisper_device",
        "settings-whisper-power-note",
    ] {
        assert!(
            view.debug_bounds(selector).is_some(),
            "{selector} should show for the local engine"
        );
    }

    // Model choice: the segmented control queues the canonical value.
    click(view, "settings-whisper_model-small_q8_0");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("whisper_model"))
            .map(String::as_str),
        Some("small_q8_0")
    );
    // Accepting the model change makes the card follow the new selection and
    // read that model's status instead of showing the old model's state.
    let mut changed_model = local.clone();
    changed_model.whisper_model = WhisperModel::SmallQ8_0;
    probe.core.accept_settings(&changed_model);
    pump(cx, Some(view));
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().0.is_some())
    });
    redraw(view);
    assert_eq!(
        probe.services.model_status_models().last().copied(),
        Some(WhisperModel::SmallQ8_0),
        "the model card reads the newly selected model's status"
    );
    click(view, "settings-whisper_device-vulkan");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("whisper_device"))
            .map(String::as_str),
        Some("vulkan")
    );
    click(view, "switch-Adapt encoder to audio length");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("whisper_adaptive_audio_ctx"))
            .map(String::as_str),
        Some("true")
    );

    // Numeric tuning fields validate inline and send canonical strings.
    let beam = field_focus(view, &root, "whisper_beam");
    focus_and_type(view, &beam, "0", true);
    assert!(
        view.debug_bounds("settings-error-whisper_beam").is_some(),
        "beam 0 is refused inline"
    );
    focus_and_type(view, &beam, "2", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("whisper_beam"))
            .map(String::as_str),
        Some("2")
    );
    let threads = field_focus(view, &root, "whisper_threads");
    focus_and_type(view, &threads, "12 threads", true);
    assert!(
        view.debug_bounds("settings-error-whisper_threads")
            .is_some(),
        "a non-integer thread count is refused inline"
    );
    focus_and_type(view, &threads, "8", true);
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("whisper_threads"))
            .map(String::as_str),
        Some("8")
    );
}

#[gpui_kit::gpui::test]
fn settings_local_model_missing_downloads_only_on_click_and_becomes_ready(
    cx: &mut gpui::TestAppContext,
) {
    let services = FakeServices::default();
    services.set_model_status(fake_model_missing());
    services.set_download_result(Ok(fake_model_ready()));
    let local = Settings {
        engine: Engine::Whisper,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe_with(cx, local, services);
    let main = open_panel_window(cx, &probe, 1200., 1800.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().0.is_some())
    });
    redraw(view);
    let (status, busy, error) = view.read(|cx| root.read(cx).settings_model_card_state());
    assert_eq!(status, Some(fake_model_missing()));
    assert!(!busy);
    assert!(error.is_none());
    assert_eq!(
        probe.services.download_calls(),
        0,
        "opening the pane and reading status never auto-downloads"
    );
    assert!(view.debug_bounds("settings-missing-requirement").is_some());
    assert!(view.debug_bounds("settings-model-card").is_some());
    assert!(view.debug_bounds("settings-model-status").is_some());
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_download_control()),
        (true, true, "Download")
    );
    pump(cx, Some(view));
    assert_eq!(
        probe.services.download_calls(),
        0,
        "waiting on the timer pump never auto-downloads"
    );

    click(view, "settings-model-download");
    pump_until(cx, view, |view| {
        view.read(|cx| {
            root.read(cx)
                .settings_model_card_state()
                .0
                .as_ref()
                .is_some_and(|status| status.is_ready())
        })
    });
    redraw(view);
    assert_eq!(probe.services.download_calls(), 1);
    let (status, busy, error) = view.read(|cx| root.read(cx).settings_model_card_state());
    assert_eq!(status, Some(fake_model_ready()));
    assert!(!busy);
    assert!(error.is_none());
    assert_eq!(
        status.unwrap().summary_line(),
        fake_model_ready().summary_line()
    );
    assert!(view.debug_bounds("settings-model-card").is_some());
    assert!(view.debug_bounds("settings-model-status").is_some());
    assert!(
        view.debug_bounds("settings-model-download").is_none(),
        "the Download action is hidden once the model is ready"
    );
    assert!(
        view.debug_bounds("settings-missing-requirement").is_none(),
        "the missing hint clears once the model is ready"
    );
}

#[gpui_kit::gpui::test]
fn settings_local_model_downloading_shows_progress(cx: &mut gpui::TestAppContext) {
    let services = FakeServices::default();
    // The pinned model has an odd byte count, so the helper's percent input
    // rounds down (50 becomes 49). Use an exact half-full status to prove the
    // card renders a real 50% progress line.
    let half = ModelStatusView::Downloading {
        downloaded: 50_000_000,
        total: 100_000_000,
    };
    services.set_model_status(half.clone());
    let local = Settings {
        engine: Engine::Whisper,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe_with(cx, local, services);
    let main = open_panel_window(cx, &probe, 1200., 1500.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    pump_until(cx, view, |view| {
        view.read(|cx| {
            root.read(cx)
                .settings_model_card_state()
                .0
                .as_ref()
                .and_then(|status| status.progress_percent())
                == Some(50)
        })
    });
    redraw(view);
    let (status, busy, error) = view.read(|cx| root.read(cx).settings_model_card_state());
    let status = status.expect("model status seeded through PanelServices");
    assert_eq!(status, half);
    assert_eq!(status.progress_percent(), Some(50));
    assert!(
        status.summary_line().contains("50%"),
        "the status line renders the partial-download percentage"
    );
    assert!(!busy);
    assert!(error.is_none());
    assert!(view.debug_bounds("settings-model-status").is_some());
    assert!(view.debug_bounds("settings-model-download").is_some());
    assert!(view.debug_bounds("settings-missing-requirement").is_some());
    // A `Downloading` status with our own job idle is a stale `.part` from a
    // crashed/abandoned run: the action stays enabled so the user can restart
    // the download (the core removes and rewrites the partial file).
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_download_control()),
        (true, true, "Download")
    );
    let bounds = view
        .debug_bounds("settings-model-download")
        .expect("Download action draws for a stale partial");
    let center = Point {
        x: bounds.origin.x + bounds.size.width / 2.,
        y: bounds.origin.y + bounds.size.height / 2.,
    };
    view.simulate_click(center, Modifiers::default());
    let (_, busy_after_click, _) = view.read(|cx| root.read(cx).settings_model_card_state());
    assert!(
        busy_after_click,
        "the explicit click starts the download job"
    );
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_download_control()),
        (true, false, "Downloading…"),
        "the action is disabled only while this UI's download job runs"
    );
    view.run_until_parked();
    redraw(view);
    pump_until(cx, view, |view| {
        view.read(|cx| {
            let (status, busy, error) = root.read(cx).settings_model_card_state();
            !busy && error.is_none() && status.is_some_and(|status| status.is_ready())
        })
    });
    redraw(view);
    assert_eq!(probe.services.download_calls(), 1);
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_card_state().0),
        Some(fake_model_ready())
    );
    assert!(view.debug_bounds("settings-model-download").is_none());
    assert!(view.debug_bounds("settings-missing-requirement").is_none());
}

#[gpui_kit::gpui::test]
fn settings_model_download_error_shows_safe_text_and_allows_retry(cx: &mut gpui::TestAppContext) {
    let services = FakeServices::default();
    services.set_model_status(fake_model_missing());
    services.set_download_result(Err("simulated network failure".to_string()));
    let local = Settings {
        engine: Engine::Whisper,
        ..Settings::default()
    };
    let (probe, _home, _environment) = background_settings_probe_with(cx, local, services);
    let main = open_panel_window(cx, &probe, 1200., 1800.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().0.is_some())
    });
    redraw(view);
    click(view, "settings-model-download");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).settings_model_card_state().2.is_some())
    });
    redraw(view);
    assert_eq!(probe.services.download_calls(), 1);
    let (status, busy, error) = view.read(|cx| root.read(cx).settings_model_card_state());
    assert!(!busy);
    let error = error.expect("safe download error");
    assert!(error.contains("simulated network failure"));
    assert_eq!(status, Some(fake_model_missing()));
    assert!(view.debug_bounds("settings-model-error").is_some());
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_download_control()),
        (true, true, "Retry download")
    );

    // Retry after replacing the fake outcome; the stale error clears and the
    // card reaches Ready.
    probe.services.set_model_status(fake_model_missing());
    probe.services.set_download_result(Ok(fake_model_ready()));
    click(view, "settings-model-download");
    pump_until(cx, view, |view| {
        view.read(|cx| {
            let (status, busy, error) = root.read(cx).settings_model_card_state();
            !busy && error.is_none() && status.is_some_and(|status| status.is_ready())
        })
    });
    redraw(view);
    assert_eq!(probe.services.download_calls(), 2);
    assert!(view.debug_bounds("settings-model-error").is_none());
    assert!(view.debug_bounds("settings-model-download").is_none());
    assert_eq!(
        view.read(|cx| root.read(cx).settings_model_card_state().0),
        Some(fake_model_ready())
    );
}

#[gpui_kit::gpui::test]
fn settings_cloud_without_key_shows_missing_requirement_and_fallback_switch(
    cx: &mut gpui::TestAppContext,
) {
    let (probe, _home, _environment) = background_settings_probe(cx, Settings::default());
    let main = open_panel_window(cx, &probe, 1200., 2200.);
    let view = visual(main, cx);
    let root = root_entity(view, main);

    click(view, "settings-section-dictation");
    assert!(view.debug_bounds("settings-missing-requirement").is_some());
    assert!(
        view.debug_bounds("settings-field-api_key").is_none(),
        "Dictation does not offer key editing"
    );
    click(view, "switch-Fallback to local");
    assert_eq!(
        probe
            .core
            .settings_changes()
            .last()
            .and_then(|changes| changes.get("fallback_to_local"))
            .map(String::as_str),
        Some("true")
    );
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.settings().engine),
        Engine::ElevenLabs
    );
    assert_eq!(
        view.read(|cx| root.read(cx).settings_section_key()),
        "dictation"
    );
}

#[gpui_kit::gpui::test]
fn settings_cloud_with_key_has_no_missing_requirement_hint(cx: &mut gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment_with(
        home.path(),
        "/opt/warp-scribe/bin/warp-scribe",
        &[("ELEVENLABS_API_KEY", FAKE_ENV_KEY)],
    );
    onboarding::mark_complete(&environment.paths).unwrap();
    let core = FakeCore::new();
    core.set_settings_snapshot(warp_scribe_core::settings::SettingsSnapshot::new(
        &Settings::default(),
        &environment.paths.settings_file,
        true,
    ));
    let probe = start_probe(
        cx,
        core,
        FakeServices::default(),
        ProbeOptions {
            launch: warp_scribe::host::Launch { background: true },
            initial_section: MainSection::Settings,
            environment: Some(environment.clone()),
        },
    );
    let main = open_panel_window(cx, &probe, 1200., 1800.);
    let view = visual(main, cx);
    click(view, "settings-section-dictation");
    assert!(
        view.debug_bounds("settings-row-fallback_to_local")
            .is_some()
    );
    assert!(
        view.debug_bounds("settings-missing-requirement").is_none(),
        "a configured key removes the cloud missing-requirement hint"
    );
}
