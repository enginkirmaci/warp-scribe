//! Headless T32 onboarding probes: real MainWindow via the lib boundary,
//! scratch HOME, fake core and fake panel services. No live network, API,
//! microphone, fcitx5/DBus, compositor or owner key is touched.

mod panel_support;

use std::path::Path;

use panel_support::{
    FakeCore, FakeServices, ProbeOptions, click, focus_and_type, main_window,
    onboarding_field_focus, onboarding_field_value, press_action, pump, pump_until, redraw,
    root_entity, scratch_environment, scratch_environment_with, seed_old_data, start_probe, visual,
};
use warp_scribe::host::MainSection;
use warp_scribe_core::onboarding;
use warp_scribe_core::provider::KeyCheck;
use warp_scribe_core::settings::{Settings, SettingsSnapshot};
use warp_scribe_core::snippet::{self, HYPRLAND_LOAD_LINE};

const FAKE_GOOD_KEY: &str = "probe_fake_onboarding_key_12345";
const FAKE_BAD_KEY: &str = "probe_fake_onboarding_bad_99999";
const FAKE_ENV_KEY: &str = "probe_fake_onboarding_env_77777";

fn fresh_probe(
    cx: &mut gpui::TestAppContext,
    services: FakeServices,
    environment: warp_scribe::host::HostEnvironment,
) -> panel_support::Probe {
    let core = FakeCore::new();
    start_probe(
        cx,
        core,
        services,
        ProbeOptions {
            initial_section: MainSection::History,
            environment: Some(environment),
            ..Default::default()
        },
    )
}

#[gpui_kit::gpui::test]
fn fresh_home_opens_onboarding_with_disclosure_snippet_and_skip_route(
    cx: &mut gpui::TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    let probe = fresh_probe(cx, FakeServices::default(), environment.clone());
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::Onboarding
    );
    let main = main_window(&probe, cx).expect("main window opens on onboarding");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_loaded())
    });
    redraw(view);

    assert!(view.debug_bounds("scribe-onboarding-page").is_some());
    assert!(view.debug_bounds("onboarding-privacy-disclosure").is_some());
    assert!(view.debug_bounds("onboarding-key-status").is_some());
    assert!(view.debug_bounds("onboarding-snippet-line").is_some());
    assert!(view.debug_bounds("onboarding-snippet-path").is_some());
    assert!(view.debug_bounds("onboarding-snippet-layout").is_some());
    assert!(
        view.debug_bounds("onboarding-snippet-manual-check")
            .is_some()
    );
    assert!(view.debug_bounds("onboarding-snippet-cli").is_some());
    assert!(view.debug_bounds("onboarding-not-ready").is_some());
    assert!(view.debug_bounds("onboarding-ready").is_none());
    assert!(view.debug_bounds("onboarding-ready-next-step").is_none());

    // The snippet was generated under the app folder with the installed CLI
    // path and is byte-for-byte what the snippet module renders; the owner's
    // Hyprland config is never created or edited.
    let expected_cli = Path::new("/opt/warp-scribe/bin/warp-scribe-cli");
    let expected = snippet::render(expected_cli);
    let written = std::fs::read_to_string(&environment.paths.hyprland_snippet_file)
        .expect("generated snippet exists");
    assert_eq!(written, expected);
    assert!(written.contains("hl.unbind(\"ALT + Alt_R\")"));
    assert!(written.contains("ISO_Level3_Shift"));
    assert!(written.contains(HYPRLAND_LOAD_LINE));
    assert!(written.contains("cli = \"/opt/warp-scribe/bin/warp-scribe-cli\""));
    assert!(written.contains("no Hyprland IPC"));
    assert!(
        !home.path().join(".config/hypr").exists(),
        "onboarding never creates or edits ~/.config/hypr"
    );
    let (generated, error, path, cli) = view.read(|cx| root.read(cx).onboarding_snippet_state());
    assert!(generated && error.is_none());
    assert_eq!(
        path.as_deref(),
        Some(environment.paths.hyprland_snippet_file.as_path())
    );
    assert_eq!(cli.as_deref(), Some(expected_cli));
    assert!(!view.read(|cx| root.read(cx).onboarding_is_ready()));
    let missing = view.read(|cx| root.read(cx).onboarding_missing());
    assert!(missing.contains(&"an API key"));
    assert!(missing.contains(&"the fcitx5 addon"));

    // Finishing is refused while the required steps are missing and leaves the
    // completion marker absent.
    let finish_focus = view
        .update(|_, cx| root.read(cx).onboarding_action_focus("finish"))
        .expect("finish focus");
    press_action(view, finish_focus);
    assert!(
        view.read(|cx| root.read(cx).onboarding_action_error_text())
            .is_some()
    );
    assert!(!onboarding::is_complete(&environment.paths));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::Onboarding
    );

    // Skipping is honest: not complete, History opens, and a route back stays
    // visible.
    let skip_focus = view
        .update(|_, cx| root.read(cx).onboarding_action_focus("skip"))
        .expect("skip focus");
    press_action(view, skip_focus);
    assert!(!onboarding::is_complete(&environment.paths));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::History
    );
    assert!(view.debug_bounds("scribe-history-page").is_some());
    assert!(view.debug_bounds("onboarding-not-ready-banner").is_some());
    assert!(view.debug_bounds("not-ready-continue-setup").is_some());
    click(view, "not-ready-continue-setup");
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::Onboarding
    );
    assert!(view.debug_bounds("scribe-onboarding-page").is_some());
}

#[gpui_kit::gpui::test]
fn onboarding_shows_env_key_and_old_data_import_report_without_copying(
    cx: &mut gpui::TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment_with(
        home.path(),
        "/opt/warp-scribe/bin/warp-scribe",
        &[("ELEVENLABS_API_KEY", FAKE_ENV_KEY)],
    );
    let old_config_before = {
        let imported = seed_old_data(&environment.paths, &environment.env);
        assert!(imported.imported());
        let (settings, _warnings) = Settings::load(&environment.paths.settings_file).unwrap();
        // Seed the fake core with the imported settings snapshot.
        (
            settings,
            std::fs::read_to_string(&environment.paths.old.config_file).unwrap(),
        )
    };
    let (settings, old_config_contents) = old_config_before;
    assert_eq!(settings.language, "tr");
    assert!(!environment.paths.key_file.exists());
    let core = FakeCore::new();
    core.set_settings_snapshot(SettingsSnapshot::new(
        &settings,
        &environment.paths.settings_file,
        true,
    ));
    let services = FakeServices::default();
    let probe = start_probe(
        cx,
        core,
        services,
        ProbeOptions {
            initial_section: MainSection::History,
            environment: Some(environment.clone()),
            ..Default::default()
        },
    );
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_loaded())
    });
    redraw(view);

    let (present, source, notice, error, busy) =
        view.read(|cx| root.read(cx).onboarding_key_state());
    assert!(present && !busy && error.is_none());
    assert!(notice.is_none());
    assert!(
        source
            .as_deref()
            .is_some_and(|line| line.contains("environment"))
    );
    assert!(
        !environment.paths.key_file.exists(),
        "an env key is reported but never copied into the key file"
    );
    for line in [source.as_deref(), notice.as_deref(), error.as_deref()]
        .into_iter()
        .flatten()
    {
        assert!(!line.contains(FAKE_ENV_KEY));
    }

    assert!(view.debug_bounds("onboarding-import-report").is_some());
    let lines = view.update(|_, cx| root.read(cx).onboarding_import_lines());
    let joined = lines.join("\n");
    let folded = joined.to_lowercase();
    assert!(folded.contains("old history"), "{joined}");
    assert!(folded.contains("old recordings"), "{joined}");
    assert!(folded.contains("was not imported"), "{joined}");
    assert!(joined.contains("Language: old `auto` → `tr`"), "{joined}");
    assert!(folded.contains("found in the environment"), "{joined}");
    assert!(folded.contains("keep_audio"), "{joined}");
    assert!(folded.contains("key_file"), "{joined}");
    assert!(!joined.contains(FAKE_ENV_KEY));
    // The old tree is read-only and untouched; the old history and recordings
    // remain where they were.
    assert_eq!(
        std::fs::read_to_string(&environment.paths.old.config_file).unwrap(),
        old_config_contents
    );
    assert!(environment.paths.old.history_file.is_file());
    assert!(environment.paths.old.recordings_dir.is_dir());

    // Verify the current key through the fake service: no key file is written
    // and the key is never shown.
    assert!(view.debug_bounds("onboarding-key-verify-current").is_some());
    click(view, "onboarding-key-verify-current");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_key_state().2.is_some())
    });
    redraw(view);
    assert_eq!(probe.services.verify_calls(), vec![None]);
    assert!(!environment.paths.key_file.exists());
    let (present, _source, notice, error, _busy) =
        view.read(|cx| root.read(cx).onboarding_key_state());
    assert!(present && error.is_none());
    let notice = notice.expect("verified notice");
    assert!(notice.contains("verified"));
    assert!(!notice.contains(FAKE_ENV_KEY));
    assert!(view.debug_bounds("onboarding-key-notice").is_some());
    assert!(view.debug_bounds("onboarding-key-verified").is_none());
}

#[gpui_kit::gpui::test]
fn onboarding_ready_flow_completes_once_and_completed_users_are_not_nagged(
    cx: &mut gpui::TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    let services = FakeServices::default();
    services.set_addon_status(Ok(panel_support::fake_addon_status(true, true, false)));
    let probe = fresh_probe(cx, services, environment.clone());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_loaded())
    });
    redraw(view);
    assert!(!view.read(|cx| root.read(cx).onboarding_is_ready()));

    // Enter a fake key and verify-save it; only the verified key is stored and
    // the masked field is cleared.
    let key_focus = onboarding_field_focus(view, &root);
    focus_and_type(view, &key_focus, FAKE_GOOD_KEY, false);
    assert!(view.read(|cx| root.read(cx).onboarding_key_input_masked(cx)));
    click(view, "onboarding-key-verify-save");
    pump_until(cx, view, |_| environment.paths.key_file.is_file());
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_is_ready())
    });
    redraw(view);
    assert_eq!(
        std::fs::read_to_string(&environment.paths.key_file).unwrap(),
        format!("{FAKE_GOOD_KEY}\n")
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
    let (present, source, notice, error, busy) =
        view.read(|cx| root.read(cx).onboarding_key_state());
    assert!(present && !busy && error.is_none());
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
        assert!(!line.contains(FAKE_GOOD_KEY));
    }
    assert_eq!(
        onboarding_field_value(view, &root).as_deref(),
        Some(""),
        "the masked key input clears after saving"
    );
    assert!(view.debug_bounds("onboarding-ready").is_some());
    assert!(view.debug_bounds("onboarding-not-ready").is_none());
    assert!(view.debug_bounds("onboarding-missing").is_none());
    assert!(view.debug_bounds("onboarding-ready-next-step").is_some());
    assert!(view.debug_bounds("onboarding-addon-notes").is_none());

    let finish_focus = view
        .update(|_, cx| root.read(cx).onboarding_action_focus("finish"))
        .expect("finish focus");
    press_action(view, finish_focus);
    pump(cx, Some(view));
    redraw(view);
    assert!(onboarding::is_complete(&environment.paths));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::History
    );
    assert!(view.debug_bounds("scribe-history-page").is_some());
    assert!(view.debug_bounds("onboarding-not-ready-banner").is_none());

    // A second launch with the completed marker opens History, not onboarding,
    // and shows no nag banner. Setup can still be reopened from Settings.
    let environment2 = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    let core2 = FakeCore::new();
    let probe2 = start_probe(
        cx,
        core2,
        FakeServices::default(),
        ProbeOptions {
            initial_section: MainSection::History,
            environment: Some(environment2.clone()),
            ..Default::default()
        },
    );
    assert_eq!(
        probe2.host.read_with(cx, |host, _| host.section()),
        MainSection::History
    );
    let main2 = main_window(&probe2, cx).expect("second launch window");
    let view2 = visual(main2, cx);
    let root2 = root_entity(view2, main2);
    redraw(view2);
    assert!(view2.debug_bounds("scribe-history-page").is_some());
    assert!(view2.debug_bounds("scribe-onboarding-page").is_none());
    assert!(view2.debug_bounds("onboarding-not-ready-banner").is_none());
    click(view2, "rail-settings");
    let open_focus = view2
        .update(|_, cx| root2.read(cx).settings_action_focus("open_onboarding"))
        .expect("open onboarding focus");
    press_action(view2, open_focus);
    pump(cx, Some(view2));
    redraw(view2);
    assert_eq!(
        probe2.host.read_with(cx, |host, _| host.section()),
        MainSection::Onboarding
    );
    assert!(view2.debug_bounds("scribe-onboarding-page").is_some());
}

#[gpui_kit::gpui::test]
fn onboarding_addon_install_shows_restart_needed_and_never_restarts_fcitx(
    cx: &mut gpui::TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    let services = FakeServices::default();
    services.set_addon_status(Ok(panel_support::fake_addon_status(false, false, false)));
    services.set_addon_install(Ok(panel_support::fake_install_outcome(true, false, true)));
    let probe = fresh_probe(cx, services, environment.clone());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_loaded())
    });
    redraw(view);
    assert_eq!(probe.services.addon_status_calls(), 1);
    assert_eq!(probe.services.addon_install_calls(), 0);
    assert!(view.debug_bounds("onboarding-addon-status").is_some());
    assert!(
        view.debug_bounds("onboarding-addon-restart-needed")
            .is_none()
    );

    let install_focus = view
        .update(|_, cx| root.read(cx).onboarding_action_focus("addon_install"))
        .expect("install focus");
    press_action(view, install_focus.clone());
    pump_until(cx, view, |_| probe.services.addon_install_calls() == 1);
    pump_until(cx, view, |view| {
        view.read(|cx| {
            root.read(cx)
                .onboarding_addon_state()
                .0
                .is_some_and(|s| s.restart_needed)
        })
    });
    redraw(view);
    let (status, error, notice) = view.read(|cx| root.read(cx).onboarding_addon_state());
    assert!(error.is_none());
    let status = status.expect("installed status");
    assert!(status.installed && status.restart_needed && !status.loaded);
    let notice = notice.expect("install notice");
    assert!(notice.contains("fcitx5 was not restarted"));
    assert!(
        view.debug_bounds("onboarding-addon-restart-needed")
            .is_some()
    );
    assert!(view.debug_bounds("onboarding-addon-notice").is_some());
    // The fake exposes only status/install; the app never calls a restart.
    assert_eq!(probe.services.addon_install_calls(), 1);

    // An install error is shown readably and leaves the previous status.
    probe.services.set_addon_install(Err(
        "no usable fcitx5 addon payload was found: fixture".into()
    ));
    press_action(view, install_focus);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_addon_state().1.is_some())
    });
    redraw(view);
    let (_, error, _) = view.read(|cx| root.read(cx).onboarding_addon_state());
    let error = error.expect("install error");
    assert!(error.contains("no usable fcitx5 addon payload"));
    assert!(view.debug_bounds("onboarding-addon-error").is_some());
    assert_eq!(probe.services.addon_install_calls(), 2);
}

#[gpui_kit::gpui::test]
fn onboarding_key_refusal_does_not_store_the_key(cx: &mut gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    let services = FakeServices::default();
    services.set_verify(KeyCheck::Refused {
        reason: "the API key was rejected by ElevenLabs".into(),
    });
    let probe = fresh_probe(cx, services, environment.clone());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_loaded())
    });
    redraw(view);
    let key_focus = onboarding_field_focus(view, &root);
    focus_and_type(view, &key_focus, FAKE_BAD_KEY, false);
    click(view, "onboarding-key-verify-save");
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_key_state().3.is_some())
    });
    redraw(view);
    assert!(
        !environment.paths.key_file.exists(),
        "a refused key must never be stored"
    );
    let (present, _source, notice, error, busy) =
        view.read(|cx| root.read(cx).onboarding_key_state());
    assert!(!present && !busy && notice.is_none());
    let error = error.expect("refusal reason");
    assert!(error.contains("rejected by ElevenLabs"));
    assert!(!error.contains(FAKE_BAD_KEY));
    assert!(view.debug_bounds("onboarding-key-error").is_some());
    assert_eq!(
        probe.services.verify_calls(),
        vec![Some(FAKE_BAD_KEY.to_string())]
    );
}

#[cfg(unix)]
#[gpui_kit::gpui::test]
fn onboarding_snippet_symlink_error_is_shown_and_never_writes_through_it(
    cx: &mut gpui::TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    std::fs::create_dir_all(&environment.paths.hyprland_dir).unwrap();
    let elsewhere = home.path().join("elsewhere.lua");
    std::fs::write(&elsewhere, "-- original\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &environment.paths.hyprland_snippet_file).unwrap();
    let probe = fresh_probe(cx, FakeServices::default(), environment.clone());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    pump_until(cx, view, |view| {
        view.read(|cx| root.read(cx).onboarding_loaded())
    });
    redraw(view);
    let (generated, error, _path, _cli) = view.read(|cx| root.read(cx).onboarding_snippet_state());
    assert!(!generated);
    let error = error.expect("snippet error");
    assert!(error.contains("symlink"));
    assert_eq!(
        std::fs::read_to_string(&elsewhere).unwrap(),
        "-- original\n"
    );
    assert!(view.debug_bounds("onboarding-snippet-error").is_some());
    assert!(!view.read(|cx| root.read(cx).onboarding_is_ready()));
    let _ = HYPRLAND_LOAD_LINE;
}
