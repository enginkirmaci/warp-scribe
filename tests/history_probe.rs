//! Headless T25 History probes: the real MainWindow through the lib boundary,
//! scratch HOME, fake core/panel services and deliberate sample text. No live
//! network, API, microphone, fcitx5/DBus, compositor or owner key is touched.

mod panel_support;

use std::sync::Arc;
use std::time::Duration;

use panel_support::{
    FakeCore, FakeServices, ProbeOptions, click, click_no_redraw, focus_and_type, main_window,
    press_action, pump_host, pump_until, redraw, root_entity, scratch_environment, seed_history,
    snapshot_of, start_probe, visual,
};
use warp_scribe::core_host::HistoryPasteReply;
use warp_scribe::host::MainSection;
use warp_scribe_core::onboarding;
use warp_scribe_core::session::Phase;
use warp_scribe_core::settings::Settings;

fn history_probe(
    cx: &mut gpui::TestAppContext,
    texts: &[&str],
    settings: Settings,
) -> (
    panel_support::Probe,
    tempfile::TempDir,
    warp_scribe::host::HostEnvironment,
    Arc<std::sync::Mutex<warp_scribe_core::history::History>>,
) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/warp-scribe/bin/warp-scribe");
    onboarding::mark_complete(&environment.paths).unwrap();
    let history = seed_history(&environment.paths, texts);
    let core = FakeCore::new();
    core.set_history(Arc::clone(&history));
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        core,
        FakeServices::default(),
        ProbeOptions {
            initial_section: MainSection::History,
            environment: Some(environment.clone()),
            ..Default::default()
        },
    );
    (probe, home, environment, history)
}

fn selected_text(
    view: &mut gpui::VisualTestContext,
    root: &gpui::Entity<warp_scribe::ui::window::MainWindow>,
) -> Option<String> {
    view.update(|_, cx| root.read(cx).history_selected_entry(cx).map(|e| e.text))
}

#[gpui_kit::gpui::test]
fn history_lists_searches_copies_deletes_and_clears_with_usage(cx: &mut gpui::TestAppContext) {
    let (probe, _home, environment, history) = history_probe(
        cx,
        &[
            "first sample text",
            "İstanbul sample text",
            "third sample text",
        ],
        Settings::default(),
    );
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);

    assert!(view.debug_bounds("scribe-history-page").is_some());
    assert!(view.debug_bounds("history-count").is_some());
    assert!(view.debug_bounds("history-usage").is_some());
    assert!(view.debug_bounds("history-list").is_some());
    assert!(view.debug_bounds("history-row-0").is_some());
    assert!(view.debug_bounds("history-row-1").is_some());
    assert!(view.debug_bounds("history-row-2").is_some());
    assert!(view.debug_bounds("history-detail").is_some());
    assert!(view.debug_bounds("history-detail-meta").is_some());
    assert!(view.debug_bounds("history-detail-text").is_some());

    // Newest-first rows from the shared history document.
    let visible = view.update(|_, cx| root.read(cx).history_visible_entries(cx));
    let texts: Vec<&str> = visible.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "third sample text",
            "İstanbul sample text",
            "first sample text"
        ]
    );
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("third sample text"),
        "the newest entry is selected by default"
    );
    let usage = view
        .update(|_, cx| root.read(cx).history_usage_text(cx))
        .expect("usage text");
    assert!(usage.contains("3 takes"), "usage line: {usage}");

    // Keyboard list navigation moves the selection without a pointer.
    let list_focus = view
        .update(|_, cx| root.read(cx).history_action_focus("list"))
        .expect("history list focus");
    view.update(|window, cx| window.focus(&list_focus, cx));
    view.simulate_keystrokes("down");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("İstanbul sample text")
    );
    assert!(view.debug_bounds("history-detail-text").is_some());
    view.simulate_keystrokes("end");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("first sample text")
    );
    view.simulate_keystrokes("home");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("third sample text")
    );

    // Click a row, then Copy through the keyboard-activated action: GPUI's
    // clipboard receives the transcript and the notice stays generic.
    click(view, "history-row-1");
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("İstanbul sample text")
    );
    let copy_focus = view
        .update(|_, cx| root.read(cx).history_action_focus("copy"))
        .expect("copy focus");
    press_action(view, copy_focus);
    redraw(view);
    assert_eq!(
        view.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("İstanbul sample text")
    );
    assert!(view.debug_bounds("history-notice").is_some());
    let (_, _, notice, error) = view.update(|_, cx| root.read(cx).history_clear_state());
    assert!(error.is_none());
    let notice = notice.expect("copy notice");
    assert!(!notice.contains("İstanbul"));

    // Search is Turkish-lenient through the core History::search: `istanbul`
    // finds `İstanbul`; a miss shows the empty-search state.
    let search_focus = view.update(|_, cx| root.read(cx).history_search_focus(cx));
    focus_and_type(view, &search_focus, "istanbul", false);
    redraw(view);
    let visible = view.update(|_, cx| root.read(cx).history_visible_entries(cx));
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].text, "İstanbul sample text");
    assert!(view.debug_bounds("history-row-0").is_some());
    assert!(view.debug_bounds("history-row-1").is_none());
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("İstanbul sample text")
    );

    focus_and_type(view, &search_focus, "no-such-entry", false);
    redraw(view);
    assert!(view.debug_bounds("history-empty-search").is_some());
    assert!(view.debug_bounds("history-row-0").is_none());
    assert!(view.debug_bounds("history-detail-empty").is_some());

    view.update(|window, cx| window.focus(&search_focus, cx));
    view.simulate_keystrokes("ctrl-a backspace");
    view.run_until_parked();
    redraw(view);
    assert_eq!(
        view.update(|_, cx| root.read(cx).history_visible_entries(cx).len()),
        3
    );

    // Delete writes atomically through the shared History lock/file.
    click(view, "history-row-1");
    click(view, "history-delete");
    pump_until(cx, view, |_| history.lock().unwrap().len() == 2);
    redraw(view);
    let remaining = view.update(|_, cx| root.read(cx).history_visible_entries(cx));
    assert_eq!(remaining.len(), 2);
    assert!(
        remaining
            .iter()
            .all(|entry| entry.text != "İstanbul sample text")
    );
    let disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&environment.paths.history_file).unwrap())
            .unwrap();
    assert_eq!(disk["entries"].as_array().unwrap().len(), 2);
    assert!(view.debug_bounds("history-notice").is_some());
    let usage = view
        .update(|_, cx| root.read(cx).history_usage_text(cx))
        .expect("usage text");
    assert!(
        usage.contains("2 takes"),
        "usage line after delete: {usage}"
    );

    // Two-step clear with the exact count; Cancel changes nothing.
    click(view, "history-clear");
    assert!(view.debug_bounds("history-clear-confirm-text").is_some());
    assert!(view.debug_bounds("history-clear-confirm").is_some());
    click(view, "history-clear-cancel");
    assert_eq!(history.lock().unwrap().len(), 2);
    assert!(view.debug_bounds("history-clear-confirm").is_none());
    let _ = probe;
}

#[gpui_kit::gpui::test]
fn history_clear_is_two_step_with_exact_count_and_empty_state(cx: &mut gpui::TestAppContext) {
    let (probe, _home, environment, history) =
        history_probe(cx, &["alpha sample", "beta sample"], Settings::default());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);

    click(view, "history-clear");
    assert!(view.debug_bounds("history-clear-confirm-text").is_some());
    assert!(view.debug_bounds("history-clear-confirm").is_some());
    assert!(view.debug_bounds("history-clear-cancel").is_some());
    click(view, "history-clear-cancel");
    assert_eq!(history.lock().unwrap().len(), 2);
    assert!(view.debug_bounds("history-clear-confirm").is_none());

    let (armed, clearing, _, _) = view.update(|_, cx| root.read(cx).history_clear_state());
    assert!(!armed && !clearing);

    click(view, "history-clear");
    click(view, "history-clear-confirm");
    pump_until(cx, view, |_| history.lock().unwrap().is_empty());
    redraw(view);
    assert_eq!(probe.core.history_clear_calls(), vec![true]);
    assert!(view.debug_bounds("history-notice").is_some());
    assert!(view.debug_bounds("history-empty").is_some());
    assert!(view.debug_bounds("history-detail-empty").is_some());
    let disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&environment.paths.history_file).unwrap())
            .unwrap();
    assert_eq!(disk["entries"].as_array().unwrap().len(), 0);
}

#[gpui_kit::gpui::test]
fn history_view_refreshes_on_external_append_and_clear(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment, history) =
        history_probe(cx, &["initial sample"], Settings::default());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);
    assert!(view.debug_bounds("history-row-0").is_some());
    assert!(view.debug_bounds("history-row-1").is_none());

    // Another writer (CLI/controller) appends to the shared document while
    // the window stays open: the pump notices the new signature and the view
    // repaints newest-first.
    let now = warp_scribe_core::history::now_ms();
    {
        let mut history = history.lock().unwrap();
        let entry = warp_scribe_core::history::Entry::finished(
            "scribe_v3_live",
            "auto",
            "external append sample",
            Duration::from_secs(1),
            now.saturating_add(1),
        );
        history.append(entry).unwrap();
    }
    pump_host(cx, 1);
    redraw(view);
    let visible = view.update(|_, cx| root.read(cx).history_visible_entries(cx));
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0].text, "external append sample");
    assert!(view.debug_bounds("history-row-1").is_some());
    assert_eq!(
        selected_text(view, &root).as_deref(),
        Some("external append sample")
    );

    // An external clear (for example `history clear --yes`) empties the open
    // view without a manual reload.
    history.lock().unwrap().clear().unwrap();
    pump_host(cx, 1);
    redraw(view);
    assert!(
        view.update(|_, cx| root.read(cx).history_visible_entries(cx))
            .is_empty()
    );
    assert!(view.debug_bounds("history-empty").is_some());
    assert!(view.debug_bounds("history-row-0").is_none());
    let _ = probe;
}

#[gpui_kit::gpui::test]
fn history_paste_hides_the_window_waits_then_inserts_once(cx: &mut gpui::TestAppContext) {
    let settings = Settings {
        close_to_tray: false,
        ..Settings::default()
    };
    let (probe, _home, _environment, _history) =
        history_probe(cx, &["paste commit sample"], settings);
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let root = root_entity(view, main);
    redraw(view);
    let entry_id = view
        .update(|_, cx| root.read(cx).history_selected_entry(cx))
        .expect("selected entry")
        .id;
    probe.core.set_paste_reply(Ok(HistoryPasteReply {
        outcome: "committed".into(),
        note: Some("Pasted 19 characters.".into()),
    }));

    // Paste hides the window without taking the close-to-tray/quitting path,
    // and does not call the core before the focus-settle delay.
    click_no_redraw(view, "history-paste");
    assert!(
        main_window(&probe, cx).is_none(),
        "window hides before pasting"
    );
    assert!(
        !probe.host.read_with(cx, |host, _| host.is_quitting()),
        "hiding for paste never takes the explicit-quit path, even with close_to_tray off"
    );
    assert!(probe.core.paste_calls().is_empty());
    pump_host(cx, 1);
    assert!(
        probe.core.paste_calls().is_empty(),
        "the external target gets a settle delay before paste-last"
    );

    let mut settled = false;
    for _ in 0..20 {
        pump_host(cx, 1);
        if probe
            .host
            .read_with(cx, |host, _| host.paste_outcome().is_some())
        {
            settled = true;
            break;
        }
    }
    assert!(settled, "paste finished after the settle delay");
    assert_eq!(probe.core.paste_calls(), vec![Some(entry_id)]);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.paste_outcome().map(str::to_string)),
        Some("committed".to_string())
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.last_paste_notice().map(str::to_string))
            .is_some_and(|note| note.contains("Pasted"))
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.last_paste_error().is_none())
    );
    assert!(
        main_window(&probe, cx).is_none(),
        "a committed paste leaves the external target focused"
    );
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    // Never more than one insertion for one request.
    pump_host(cx, 5);
    assert_eq!(probe.core.paste_calls().len(), 1);

    // Reopening from the tray shows History with the safe notice.
    probe
        .host
        .update(cx, |host, cx| host.open_or_raise_main(cx));
    pump_host(cx, 1);
    let reopened = main_window(&probe, cx).expect("reopened window");
    let view2 = visual(reopened, cx);
    let _root2 = root_entity(view2, reopened);
    redraw(view2);
    assert!(view2.debug_bounds("scribe-history-page").is_some());
    assert!(view2.debug_bounds("history-paste-notice").is_some());
}

#[gpui_kit::gpui::test]
fn history_paste_falls_back_to_copy_message_and_errors_reopen(cx: &mut gpui::TestAppContext) {
    let (probe, _home, _environment, _history) =
        history_probe(cx, &["paste fallback sample"], Settings::default());
    let main = main_window(&probe, cx).expect("main window");
    let view = visual(main, cx);
    let _root = root_entity(view, main);
    redraw(view);
    probe.core.set_paste_reply(Ok(HistoryPasteReply {
        outcome: "copied".into(),
        note: Some("Copied to clipboard instead: Warp Scribe is focused.".into()),
    }));

    click_no_redraw(view, "history-paste");
    assert!(main_window(&probe, cx).is_none());
    let mut reopened = false;
    for _ in 0..20 {
        pump_host(cx, 1);
        if probe
            .host
            .read_with(cx, |host, _| host.paste_outcome().is_some())
            && main_window(&probe, cx).is_some()
        {
            reopened = true;
            break;
        }
    }
    assert!(
        reopened,
        "copied fallback reopens the window with the message"
    );
    assert_eq!(probe.core.paste_calls().len(), 1);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.paste_outcome().map(str::to_string)),
        Some("copied".to_string())
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.last_paste_notice().map(str::to_string))
            .is_some_and(|note| note.contains("Warp Scribe is focused"))
    );
    let main2 = main_window(&probe, cx).expect("reopened window");
    let view2 = visual(main2, cx);
    let root2 = root_entity(view2, main2);
    redraw(view2);
    assert!(view2.debug_bounds("history-paste-notice").is_some());
    assert!(view2.debug_bounds("history-paste-error").is_none());
    let (_armed, _clearing, _notice, error) =
        view2.update(|_, cx| root2.read(cx).history_clear_state());
    assert!(error.is_none());
    // No duplicate call on later pump ticks.
    pump_host(cx, 4);
    assert_eq!(probe.core.paste_calls().len(), 1);

    // A core refusal reopens the window with a readable error.
    probe
        .core
        .set_paste_reply(Err("the core refused to paste the history entry".into()));
    click_no_redraw(view2, "history-paste");
    assert!(main_window(&probe, cx).is_none());
    let mut errored = false;
    for _ in 0..20 {
        pump_host(cx, 1);
        if probe
            .host
            .read_with(cx, |host, _| host.last_paste_error().is_some())
            && main_window(&probe, cx).is_some()
        {
            errored = true;
            break;
        }
    }
    assert!(errored, "a paste error reopens the window");
    assert_eq!(probe.core.paste_calls().len(), 2);
    let main3 = main_window(&probe, cx).expect("reopened after error");
    let view3 = visual(main3, cx);
    let _root3 = root_entity(view3, main3);
    redraw(view3);
    assert!(view3.debug_bounds("history-paste-error").is_some());

    // While a take is running the Paste action is visibly disabled and never
    // hides the window or calls the core.
    probe.core.set_phase(Phase::Recording);
    pump_host(cx, 1);
    redraw(view3);
    click(view3, "history-paste");
    assert!(main_window(&probe, cx).is_some());
    assert_eq!(probe.core.paste_calls().len(), 2);
}

// The production token-only fallback window probe has no real tracker: a
// history re-paste must copy once and never ask the addon for a focus token or
// commit a string, even though the fallback's `active()` returns a stable
// external identity for ordinary dictation.
//
// Linux-only: this exercises `core_link`'s Wayland-less `AppWindowProbe`
// fallback seam. On Windows the production router uses the native
// `WindowsInput` target probe instead, so there is no such fallback to test.
#[cfg(target_os = "linux")]
struct NeverAddon(std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[cfg(target_os = "linux")]
impl warp_scribe_core::fcitx::AddonClient for NeverAddon {
    fn focus_token(
        &self,
    ) -> warp_scribe_core::fcitx::AddonFuture<'_, Result<String, warp_scribe_core::fcitx::AddonError>>
    {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok("unexpected-token".into()) })
    }

    fn set_preedit_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> warp_scribe_core::fcitx::AddonFuture<'a, Result<(), warp_scribe_core::fcitx::AddonError>>
    {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn commit_string_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> warp_scribe_core::fcitx::AddonFuture<'a, Result<(), warp_scribe_core::fcitx::AddonError>>
    {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn probe(
        &self,
    ) -> warp_scribe_core::fcitx::AddonFuture<'_, Result<(), warp_scribe_core::fcitx::AddonError>>
    {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

#[cfg(target_os = "linux")]
struct RecordingClipboard(Arc<std::sync::Mutex<Vec<String>>>);

#[cfg(target_os = "linux")]
impl warp_scribe_core::inject::PasteSink for RecordingClipboard {
    async fn copy(&self, text: &str) -> Result<(), warp_scribe_core::inject::InjectError> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

#[cfg(target_os = "linux")]
struct SilentNotifier;

#[cfg(target_os = "linux")]
impl warp_scribe_core::inject::Notifier for SilentNotifier {
    fn notify(&self, _message: &str) {}
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn production_fallback_window_probe_copies_history_instead_of_committing() {
    use warp_scribe_core::inject::{HistoryPasteOutcome, InjectSettings, Router, WindowProbe};

    let fallback = warp_scribe::core_link::fallback_app_window_probe_for_probe();
    assert!(
        !fallback.can_verify_target(),
        "the token-only production fallback cannot verify an external target"
    );
    let addon_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let copied = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut router = Router::new(
        NeverAddon(Arc::clone(&addon_calls)),
        fallback,
        RecordingClipboard(Arc::clone(&copied)),
        SilentNotifier,
        InjectSettings::default(),
    );
    let result = router
        .paste_history("fallback window sample")
        .await
        .expect("fallback history paste copies successfully");
    match result.outcome {
        HistoryPasteOutcome::Copied { reason } => {
            assert!(
                reason.contains("window tracker is unavailable"),
                "reason names the missing tracker: {reason}"
            );
        }
        other => panic!("expected copied fallback, got {other:?}"),
    }
    assert!(result.message.contains("Copied to clipboard instead"));
    assert_eq!(*copied.lock().unwrap(), vec!["fallback window sample"]);
    assert_eq!(addon_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(!router.committed().contains("fallback window sample"));
    assert!(!router.pending().contains("fallback window sample"));
}
