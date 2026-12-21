//! Headless probes for the T21 production host shell: a retained app-level
//! host, the placeholder main window, the non-focusing layer-shell overlay,
//! tray event delivery, core snapshot/update pumping, close-to-tray and the
//! explicit quit path.
//!
//! The headless core (T19/T20) is represented by a small fake snapshot behind
//! `CoreBackend`; the real door/instance/integration is exercised by the live
//! owner-assisted check and the separate core/CLI probes. Focus, placement and
//! the SNI host remain real-desktop facts recorded in ADR 0005.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, Point, TestAppContext, VisualTestContext,
    WindowBounds, px, size,
};
use warp_scribe::core_host::{
    CoreBackend, CoreCommand, CoreSnapshot, CoreUpdate, FinishOutcome, HeldPlayer, HostRequest,
    InsertOutcome, LevelFrame, SettingsApplyResult,
};
use warp_scribe::host::{
    Host, HostConfig, HostEnvironment, HostEvent, Launch, MainSection, OVERLAY_WATCHDOG,
};
use warp_scribe::overlay::{
    BAND_METER_HEIGHT, BAND_WIDTH, COPIED_MS, DONE_MS, ERROR_MS, NO_SPEECH_MS,
    OVERLAY_BATCH_CANCEL_CARD_WIDTH, OVERLAY_BATCH_CARD_HEIGHT, OVERLAY_BATCH_CARD_WIDTH,
    OVERLAY_CARD_HEIGHT, OVERLAY_CARD_WIDTH, OVERLAY_MIC_HEIGHT, OVERLAY_MIC_WIDTH, OverlayMode,
    OverlayPolicy, OverlayView, TRANSCRIBING_DOT_COUNT,
};
use warp_scribe::tray::TrayPhase;
use warp_scribe::ui::window::MainWindow;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::session::Phase;
use warp_scribe_core::settings::{
    DictationMode, Engine, InjectMode, Settings, SettingsSnapshot, WindowBox,
};
use warpui_kit_core::about::{self, AppId};

#[derive(Default)]
struct FakeState {
    snapshot: CoreSnapshot,
    updates: Vec<CoreUpdate>,
    commands: Vec<CoreCommand>,
    host_requests: Vec<HostRequest>,
    shutdowns: usize,
    endpoint_files: Option<(PathBuf, PathBuf)>,
    settings: Option<SettingsSnapshot>,
    settings_changes: Vec<BTreeMap<String, String>>,
    window_box_calls: Vec<Option<WindowBox>>,
    persist_window_box: bool,
    retries: usize,
    media_resumes: usize,
}

/// A scriptable core behind `CoreBackend`. It records tray commands and
/// explicit shutdowns and can relay door requests exactly like the production
/// core does.
#[derive(Clone)]
struct FakeCore(Arc<Mutex<FakeState>>);

impl FakeCore {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(FakeState {
            settings: Some(default_settings_snapshot()),
            ..Default::default()
        })))
    }

    fn with_endpoints(dir: &std::path::Path) -> Self {
        let port = dir.join("ipc.port");
        let token = dir.join("ipc.token");
        std::fs::write(&port, "45454\n").unwrap();
        std::fs::write(&token, "probe-token\n").unwrap();
        Self(Arc::new(Mutex::new(FakeState {
            endpoint_files: Some((port, token)),
            settings: Some(default_settings_snapshot()),
            ..Default::default()
        })))
    }

    fn set_snapshot(&self, snapshot: CoreSnapshot) {
        self.0.lock().unwrap().snapshot = snapshot;
    }

    fn set_phase(&self, phase: Phase) {
        self.0.lock().unwrap().snapshot.phase = phase;
    }

    fn push_update(&self, update: CoreUpdate) {
        let mut state = self.0.lock().unwrap();
        // Mirror the production core's in-memory settings mirror so a later
        // window-box response carries the latest snapshot instead of a stale
        // one.
        match &update {
            CoreUpdate::SettingsUpdated(snapshot) => state.settings = Some(snapshot.clone()),
            CoreUpdate::SettingsApplied(result) if result.ok => {
                if let Some(snapshot) = &result.snapshot {
                    state.settings = Some(snapshot.clone());
                }
            }
            _ => {}
        }
        state.updates.push(update);
    }

    fn push_request(&self, request: HostRequest) {
        self.0.lock().unwrap().host_requests.push(request);
    }

    fn commands(&self) -> Vec<CoreCommand> {
        self.0.lock().unwrap().commands.clone()
    }

    fn shutdowns(&self) -> usize {
        self.0.lock().unwrap().shutdowns
    }

    fn retries(&self) -> usize {
        self.0.lock().unwrap().retries
    }

    fn media_resumes(&self) -> usize {
        self.0.lock().unwrap().media_resumes
    }

    fn settings_changes(&self) -> Vec<BTreeMap<String, String>> {
        self.0.lock().unwrap().settings_changes.clone()
    }

    fn set_settings_snapshot(&self, snapshot: SettingsSnapshot) {
        self.0.lock().unwrap().settings = Some(snapshot);
    }

    fn set_persist_window_box(&self, persist: bool) {
        self.0.lock().unwrap().persist_window_box = persist;
    }

    fn window_box_calls(&self) -> Vec<Option<WindowBox>> {
        self.0.lock().unwrap().window_box_calls.clone()
    }
}

impl CoreBackend for FakeCore {
    fn snapshot(&self) -> CoreSnapshot {
        self.0.lock().unwrap().snapshot.clone()
    }

    fn command(&self, command: CoreCommand) {
        self.0.lock().unwrap().commands.push(command);
    }

    fn take_host_requests(&self) -> Vec<HostRequest> {
        std::mem::take(&mut self.0.lock().unwrap().host_requests)
    }

    fn take_updates(&self) -> Vec<CoreUpdate> {
        std::mem::take(&mut self.0.lock().unwrap().updates)
    }

    fn shutdown(&self) {
        let mut state = self.0.lock().unwrap();
        state.shutdowns += 1;
        if let Some((port, token)) = state.endpoint_files.take() {
            let _ = std::fs::remove_file(port);
            let _ = std::fs::remove_file(token);
        }
    }

    fn settings_snapshot(&self) -> Option<SettingsSnapshot> {
        self.0.lock().unwrap().settings.clone()
    }

    fn set_settings(&self, changes: BTreeMap<String, String>) {
        self.0.lock().unwrap().settings_changes.push(changes);
    }

    fn set_window_box(&self, window_box: Option<WindowBox>) -> Result<SettingsSnapshot, String> {
        let mut state = self.0.lock().unwrap();
        state.window_box_calls.push(window_box);
        let Some(current) = state.settings.clone() else {
            return Err("no settings snapshot in fake".into());
        };
        let boxed = window_box.and_then(WindowBox::sane);
        if state.persist_window_box {
            let path = std::path::PathBuf::from(&current.path);
            let (mut disk, _warnings) = Settings::load(&path).map_err(|e| e.to_string())?;
            disk.window_box = boxed;
            disk.save(&path).map_err(|e| e.to_string())?;
        }
        let mut updated = current;
        updated.settings.window_box = boxed;
        state.settings = Some(updated.clone());
        Ok(updated)
    }

    fn retry_last(&self) -> bool {
        self.0.lock().unwrap().retries += 1;
        true
    }

    fn resume_media(&self) -> bool {
        self.0.lock().unwrap().media_resumes += 1;
        true
    }
}

fn default_settings_snapshot() -> SettingsSnapshot {
    SettingsSnapshot::new(
        &Settings::default(),
        std::path::Path::new("/tmp/probe-settings.json"),
        false,
    )
}

fn snapshot_of(settings: &Settings) -> SettingsSnapshot {
    SettingsSnapshot::new(
        settings,
        std::path::Path::new("/tmp/probe-settings.json"),
        false,
    )
}

/// Scratch-only process environment: Unix reads HOME, Windows prefers
/// USERPROFILE; both point at the same temporary home so no probe can resolve
/// the owner's real profile or ~/.warp.
fn scratch_env(home: &std::path::Path) -> Env {
    let home = home.to_string_lossy().into_owned();
    Env::new([("HOME", home.clone()), ("USERPROFILE", home)])
}

fn scratch_environment(home: &std::path::Path, executable: &str) -> HostEnvironment {
    let env = scratch_env(home);
    let paths = Paths::discover(&env).expect("scratch paths");
    HostEnvironment {
        env,
        paths,
        executable: PathBuf::from(executable),
    }
}

struct Probe {
    host: Entity<Host>,
    events: mpsc::Sender<HostEvent>,
    core: FakeCore,
}

fn start_probe(
    cx: &mut TestAppContext,
    launch: Launch,
    policy: OverlayPolicy,
    core: FakeCore,
) -> Probe {
    start_probe_with(cx, launch, policy, core, None, MainSection::History, false)
}

fn start_probe_with(
    cx: &mut TestAppContext,
    launch: Launch,
    policy: OverlayPolicy,
    core: FakeCore,
    environment: Option<HostEnvironment>,
    initial_section: MainSection,
    initial_license_open: bool,
) -> Probe {
    cx.update(gpui_kit::init);
    cx.update(warp_scribe::theme::apply_kit_theme);
    let (events_tx, events_rx) = mpsc::channel();
    let config = HostConfig {
        launch,
        overlay_policy: policy,
        core: Box::new(core.clone()),
        events_tx: events_tx.clone(),
        events_rx,
        start_tray: false,
        environment,
        initial_section,
        initial_license_open,
    };
    let host = cx.update(|cx| cx.new(|cx| Host::new(config, cx)));
    host.update(cx, |host, cx| host.start(cx));
    cx.run_until_parked();
    Probe {
        host,
        events: events_tx,
        core,
    }
}

/// Advance the fake clock past one pump tick and run the foreground pump.
fn pump(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
}

/// Advance the fake clock by `duration` and let the pump loop run.
fn advance(cx: &mut TestAppContext, duration: Duration) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

fn mode(probe: &Probe, cx: &TestAppContext) -> OverlayMode {
    probe
        .host
        .read_with(cx, |host, _| host.overlay_mode().clone())
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} missing from the frame"));
    let center = Point {
        x: bounds.origin.x + bounds.size.width / 2.,
        y: bounds.origin.y + bounds.size.height / 2.,
    };
    cx.simulate_click(center, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| drop(window.draw(cx)));
}

fn main_window(probe: &Probe, cx: &TestAppContext) -> Option<gpui::AnyWindowHandle> {
    probe.host.read_with(cx, |host, _| host.main_window())
}

fn overlay_window(probe: &Probe, cx: &TestAppContext) -> Option<gpui::AnyWindowHandle> {
    probe.host.read_with(cx, |host, _| host.overlay_window())
}

#[gpui_kit::gpui::test]
fn a_normal_launch_opens_main_and_closing_it_keeps_host_core_and_tray_alive(
    cx: &mut TestAppContext,
) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
    );
    let main = main_window(&probe, cx).expect("a normal launch opens the main window");

    // The real suite view renders: root, titlebar, rail and the History page.
    let mut view = VisualTestContext::from_window(main, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-main").is_some());
    assert!(view.debug_bounds("scribe-titlebar").is_some());
    assert!(view.debug_bounds("scribe-history-page").is_some());
    drop(view);

    // Closing the main window removes the window, not the host, core or tray.
    probe.host.update(cx, |host, cx| host.close_main(cx));
    cx.run_until_parked();
    pump(cx);
    assert!(main_window(&probe, cx).is_none());
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 0);

    // Reopening from the tray/forwarded open creates one window again, never
    // a second one on repeated requests.
    probe.events.send(HostEvent::Open).unwrap();
    probe.events.send(HostEvent::Open).unwrap();
    pump(cx);
    let reopened = main_window(&probe, cx).expect("open reopens the main window");
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    cx.update_window(reopened, |_, window, cx| drop(window.draw(cx)))
        .expect("reopened window draws");

    // The host is still alive and still forwards tray commands to the core.
    probe.events.send(HostEvent::Start).unwrap();
    pump(cx);
    assert_eq!(probe.core.commands(), vec![CoreCommand::Start]);
}

#[gpui_kit::gpui::test]
fn background_launch_opens_no_window_until_an_open_request_comes(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
    );
    assert!(main_window(&probe, cx).is_none());
    assert_eq!(cx.update(|cx| cx.windows().len()), 0);

    probe.events.send(HostEvent::Open).unwrap();
    pump(cx);
    assert!(main_window(&probe, cx).is_some());
}

#[gpui_kit::gpui::test]
fn the_host_is_retained_for_the_app_lifetime_without_any_window_handle(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(warp_scribe::theme::apply_kit_theme);
    let (events_tx, events_rx) = mpsc::channel();
    let core = FakeCore::new();
    let host = cx.update(|cx| {
        cx.new(|cx| {
            Host::new(
                HostConfig {
                    launch: Launch { background: true },
                    overlay_policy: OverlayPolicy::WaylandLayerShell,
                    core: Box::new(core),
                    events_tx: events_tx.clone(),
                    events_rx,
                    start_tray: false,
                    environment: None,
                    initial_section: MainSection::History,
                    initial_license_open: false,
                },
                cx,
            )
        })
    });
    host.update(cx, |host, cx| host.start(cx));
    assert_eq!(cx.update(|cx| cx.windows().len()), 0);
    // Main's local handle leaves its run closure; only the app-level
    // retention keeps the background host alive for the tray and the core.
    drop(host);

    events_tx
        .send(HostEvent::Open)
        .expect("the host is retained");
    pump(cx);
    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        1,
        "the retained host still drains events and opens the main window"
    );
}

#[gpui_kit::gpui::test]
fn core_snapshot_and_updates_drive_tray_phase_and_overlay(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    core.set_snapshot(CoreSnapshot {
        phase: Phase::Recording,
        model: "scribe_v3_live".into(),
        ..Default::default()
    });
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );

    assert_eq!(
        probe.host.read_with(cx, |host, _| host.tray_phase()),
        TrayPhase::Recording
    );
    let overlay = overlay_window(&probe, cx).expect("recording shows the overlay");
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.snapshot().is_active())
    );

    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay").is_some());
    assert!(
        view.debug_bounds("scribe-overlay-engine").is_none(),
        "the overlay no longer carries an engine/model label"
    );
    drop(view);

    // A live partial update reaches the host (and repaints the overlay).
    probe
        .core
        .push_update(CoreUpdate::Partial(Some("hello wor".into())));
    pump(cx);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.partial().map(str::to_string)),
        Some("hello wor".to_string())
    );

    // Finalising keeps the overlay and moves the tray to transcribing.
    probe.core.set_phase(Phase::Finalising);
    pump(cx);
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.tray_phase()),
        TrayPhase::Transcribing
    );
    assert!(overlay_window(&probe, cx).is_some());

    // Idle hides the overlay, clears the live text and quiets the tray.
    probe.core.set_phase(Phase::Idle);
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.tray_phase()),
        TrayPhase::Idle
    );
    assert!(probe.host.read_with(cx, |host, _| host.partial().is_none()));

    // Error shows the short error card (safe sentence) and reports through
    // the tray/snapshot; it dismisses after the old 1,600 ms.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("the microphone is unavailable".into()),
        ..Default::default()
    });
    pump(cx);
    assert!(overlay_window(&probe, cx).is_some());
    assert!(matches!(
        probe.host.read_with(cx, |host, _| host.overlay_mode().clone()),
        OverlayMode::Error { message } if message.contains("microphone")
    ));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.tray_phase()),
        TrayPhase::Error
    );
    assert!(probe.host.read_with(cx, |host, _| {
        host.snapshot().detail().contains("microphone")
    }));
    cx.executor().advance_clock(Duration::from_millis(1_700));
    cx.run_until_parked();
    pump(cx);
    assert!(
        overlay_window(&probe, cx).is_none(),
        "the error card dismisses on its timer"
    );
}

#[gpui_kit::gpui::test]
fn the_overlay_is_recreated_for_each_new_take(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(overlay_window(&probe, cx).is_none());

    probe.core.set_phase(Phase::Connecting);
    pump(cx);
    let first = overlay_window(&probe, cx).expect("connecting shows the overlay");

    probe.core.set_phase(Phase::Idle);
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());

    probe.core.set_phase(Phase::Recording);
    pump(cx);
    let second = overlay_window(&probe, cx).expect("a new take opens a fresh overlay");
    assert_ne!(first.window_id(), second.window_id());
}

#[gpui_kit::gpui::test]
fn core_host_requests_open_and_quit_are_relayed(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(main_window(&probe, cx).is_none());

    probe.core.push_request(HostRequest::Open);
    pump(cx);
    assert!(
        main_window(&probe, cx).is_some(),
        "a door-relayed open opens the main window"
    );

    probe.core.push_request(HostRequest::Quit);
    pump(cx);
    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 1);
}

#[gpui_kit::gpui::test]
fn tray_events_queue_commands_and_quit_runs_the_explicit_shutdown(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("scratch endpoint dir");
    let core = FakeCore::with_endpoints(dir.path());
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(dir.path().join("ipc.port").exists());

    probe.events.send(HostEvent::Start).unwrap();
    probe.events.send(HostEvent::Stop).unwrap();
    probe.events.send(HostEvent::Toggle).unwrap();
    pump(cx);
    assert_eq!(
        probe.core.commands(),
        vec![CoreCommand::Start, CoreCommand::Stop, CoreCommand::Toggle]
    );
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));

    probe.events.send(HostEvent::Quit).unwrap();
    pump(cx);
    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 1);
    assert!(main_window(&probe, cx).is_none());
    assert!(overlay_window(&probe, cx).is_none());
    assert!(
        !dir.path().join("ipc.port").exists() && !dir.path().join("ipc.token").exists(),
        "explicit quit reaches the core shutdown that retires the door endpoint"
    );
}

#[gpui_kit::gpui::test]
fn a_disabled_overlay_policy_creates_no_window_and_records_the_reason(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    core.set_phase(Phase::Recording);
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::Disabled("no layer-shell on this compositor".into()),
        core,
    );
    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        0,
        "the fallback never opens a focusable substitute window"
    );
    assert!(overlay_window(&probe, cx).is_none());
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_error().map(str::to_string))
            .as_deref(),
        Some("no layer-shell on this compositor")
    );
    assert!(probe.host.read_with(cx, |host, _| {
        host.overlay_status_label().contains("disabled")
    }));
}

#[gpui_kit::gpui::test]
fn explicit_quit_removes_overlay_and_main_before_exiting(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    core.set_phase(Phase::Recording);
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(main_window(&probe, cx).is_some());
    assert!(overlay_window(&probe, cx).is_some());

    probe.host.update(cx, |host, cx| host.quit(cx));
    cx.run_until_parked();
    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 1);
    assert!(main_window(&probe, cx).is_none());
    assert!(overlay_window(&probe, cx).is_none());
}

#[gpui_kit::gpui::test]
fn deferred_main_open_is_discarded_when_quitting(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
    );
    assert!(main_window(&probe, cx).is_none());

    // The open request is queued and the host quits before the deferred
    // creation runs. The late callback must not reopen a window for a dead
    // host.
    probe.host.update(cx, |host, cx| {
        host.open_or_raise_main(cx);
        host.quit(cx);
    });
    cx.run_until_parked();

    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert!(
        main_window(&probe, cx).is_none(),
        "a deferred main-window open is discarded after quit"
    );
    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        0,
        "no window is left behind by the stale request"
    );
    assert_eq!(probe.core.shutdowns(), 1);
}

#[gpui_kit::gpui::test]
fn deferred_overlay_open_is_discarded_when_the_phase_turns_idle(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    core.set_phase(Phase::Recording);
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(overlay_window(&probe, cx).is_some());

    // Remove the visible overlay without changing the active snapshot, queue a
    // new overlay request, then let the next pump move the core to idle before
    // the deferred creation runs.
    probe.host.update(cx, |host, cx| host.hide_overlay(cx));
    cx.run_until_parked();
    assert!(overlay_window(&probe, cx).is_none());

    probe.core.set_phase(Phase::Idle);
    probe.host.update(cx, |host, cx| {
        host.show_overlay(cx);
        let _ = host.pump(cx);
    });
    cx.run_until_parked();

    assert!(
        overlay_window(&probe, cx).is_none(),
        "a deferred overlay open is discarded once the core is no longer active"
    );
    assert_eq!(cx.update(|cx| cx.windows().len()), 0);
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));

    // The stale request cleared its scheduled flag: a later active phase can
    // still open a fresh overlay.
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert!(
        overlay_window(&probe, cx).is_some(),
        "a later active take opens a fresh overlay"
    );
}

#[gpui_kit::gpui::test]
fn deferred_overlay_open_is_discarded_when_quitting(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    core.set_phase(Phase::Recording);
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(overlay_window(&probe, cx).is_some());

    probe.host.update(cx, |host, cx| host.hide_overlay(cx));
    cx.run_until_parked();
    assert!(overlay_window(&probe, cx).is_none());

    probe.host.update(cx, |host, cx| {
        host.show_overlay(cx);
        host.quit(cx);
    });
    cx.run_until_parked();

    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert!(
        overlay_window(&probe, cx).is_none(),
        "a deferred overlay open is discarded after quit"
    );
    assert_eq!(cx.update(|cx| cx.windows().len()), 0);
    assert_eq!(probe.core.shutdowns(), 1);
}

#[gpui_kit::gpui::test]
fn overlay_input_region_failure_removes_the_mapped_layer_and_records_unavailable(
    cx: &mut TestAppContext,
) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.host.update(cx, |host, _| {
        host.simulate_overlay_input_region_failure(true)
    });

    probe.core.set_phase(Phase::Recording);
    pump(cx);

    assert!(
        overlay_window(&probe, cx).is_none(),
        "the overlay is not kept when its input region cannot be cleared"
    );
    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        0,
        "the newly created layer is removed instead of being left mapped"
    );
    let error = probe
        .host
        .read_with(cx, |host, _| host.overlay_error().map(str::to_string));
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("input region")),
        "the failure is recorded: {error:?}"
    );
    assert!(probe.host.read_with(cx, |host, _| {
        host.overlay_status_label().contains("unavailable")
    }));
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));

    // Once the failure is gone, a later active phase opens a fresh overlay.
    probe.host.update(cx, |host, _| {
        host.simulate_overlay_input_region_failure(false)
    });
    probe.core.set_phase(Phase::Idle);
    pump(cx);
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert!(overlay_window(&probe, cx).is_some());
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_error().is_none())
    );
}

// ---- T22: main window shell, About, window box -------------------------

#[gpui_kit::gpui::test]
fn the_real_window_opens_on_history_and_the_rail_switches_pages(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
    );
    let main = main_window(&probe, cx).expect("a normal launch opens the main window");
    let view = VisualTestContext::from_window(main, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-titlebar").is_some());
    assert!(view.debug_bounds("scribe-rail").is_some());
    assert!(view.debug_bounds("scribe-history-page").is_some());
    assert!(view.debug_bounds("scribe-settings-page").is_none());
    assert!(view.debug_bounds("scribe-about-page").is_none());

    click(view, "rail-settings");
    assert!(view.debug_bounds("scribe-settings-page").is_some());
    assert!(view.debug_bounds("scribe-history-page").is_none());

    click(view, "rail-about");
    assert!(view.debug_bounds("scribe-about-page").is_some());
    assert!(view.debug_bounds("about-row-scribe").is_some());

    click(view, "rail-history");
    assert!(view.debug_bounds("scribe-history-page").is_some());
    assert!(view.debug_bounds("scribe-about-page").is_none());

    // Closing the window with close-to-tray on keeps the process alive.
    click(view, "scribe-close");
    pump(cx);
    assert!(
        main_window(&probe, cx).is_none(),
        "close removes the window"
    );
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 0);
}

#[gpui_kit::gpui::test]
fn a_platform_close_request_uses_the_close_to_tray_path(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
    );
    let main = main_window(&probe, cx).expect("a normal launch opens the main window");
    let view = VisualTestContext::from_window(main, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    // A compositor/WM close request is intercepted and runs Host::close_main
    // instead of letting the platform destroy the surface first.
    assert!(
        !view.simulate_close(),
        "the platform close is routed through the host"
    );
    pump(cx);
    assert!(
        main_window(&probe, cx).is_none(),
        "close_main removes the window"
    );
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 0);
}

#[gpui_kit::gpui::test]
fn capture_hooks_open_about_and_the_mit_license_dialog(cx: &mut TestAppContext) {
    let probe = start_probe_with(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
        None,
        MainSection::About,
        true,
    );
    let main = main_window(&probe, cx).expect("the capture hook still opens the main window");
    let view = VisualTestContext::from_window(main, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-about-page").is_some());
    assert!(view.debug_bounds("about-license-dialog").is_some());
    assert!(view.debug_bounds("scribe-license-text").is_some());
    click(view, "about-license-close");
    assert!(view.debug_bounds("about-license-dialog").is_none());
    assert!(view.debug_bounds("scribe-about-page").is_some());
}

#[gpui_kit::gpui::test]
fn about_lists_installed_siblings_copies_version_and_opens_the_mit_license(
    cx: &mut TestAppContext,
) {
    let probe = start_probe_with(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
        None,
        MainSection::About,
        false,
    );
    let build = warpui_kit_core::build_info!();
    let current = about::current_member(AppId::Scribe, &build);
    let mut sibling = about::current_member(AppId::Notes, &build);
    sibling.version = "9.9.9".into();
    sibling.commit = "abc1234".into();
    sibling.channel = "dev".into();
    let host = probe.host.clone();
    let handle = cx.open_window(size(px(1400.), px(960.)), move |window, cx| {
        MainWindow::with_about(host, vec![current, sibling], false, window, cx)
    });
    let view = VisualTestContext::from_window(handle.into(), cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    // The installed family list carries both rows and the sibling's version
    // came from its own `--version` facts (seeded here to stay headless).
    assert!(view.debug_bounds("about-row-scribe").is_some());
    assert!(view.debug_bounds("about-row-notes").is_some());
    assert!(view.debug_bounds("about-version-notes").is_some());
    // Warp Scribe is MIT, never GPL.
    assert!(view.debug_bounds("about-legal-license-MIT").is_some());

    click(view, "about-copy-version");
    let copied = view
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("Copy version writes the clipboard");
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        copied.starts_with(&format!("Warp Scribe {version} (")),
        "copy line names Warp Scribe and its version: {copied:?}"
    );
    // The release workflow stamps the build facts (including the stable
    // channel on a tag); a plain local/CI build has no channel env and says
    // dev. Match the channel this build was compiled with instead of assuming
    // the untagged case.
    let expected_channel = option_env!("WARP_SUITE_CHANNEL").unwrap_or("dev");
    assert!(
        copied.ends_with(&format!("· {expected_channel}")),
        "the support line uses the build channel: {copied:?}"
    );

    click(view, "about-link-license");
    assert!(view.debug_bounds("about-license-dialog").is_some());
    assert!(view.debug_bounds("scribe-license-text").is_some());
    click(view, "about-license-close");
    assert!(view.debug_bounds("about-license-dialog").is_none());
}

fn write_settings(home: &std::path::Path, json: &str) -> (Paths, std::path::PathBuf) {
    let env = scratch_env(home);
    let paths = Paths::discover(&env).expect("scratch paths");
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::write(&paths.settings_file, json).unwrap();
    let settings_file = paths.settings_file.clone();
    (paths, settings_file)
}

#[gpui_kit::gpui::test]
fn the_window_restores_its_box_and_persists_moves_preserving_unknown_settings(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let (paths, settings_file) = write_settings(
        home.path(),
        r#"{"schema_version":1,"future_knob":true,"start_at_login":true,"window_box":{"x":40,"y":50,"w":900,"h":700}}"#,
    );
    let (settings, _) = Settings::load(&settings_file).expect("settings load");
    assert_eq!(
        settings.window_box,
        Some(WindowBox {
            x: 40,
            y: 50,
            w: 900,
            h: 700
        })
    );
    let core = FakeCore::new();
    core.set_persist_window_box(true);
    core.set_settings_snapshot(SettingsSnapshot::new(&settings, &settings_file, false));
    let environment = HostEnvironment {
        env: scratch_env(home.path()),
        paths: paths.clone(),
        executable: PathBuf::from("/opt/Warp Scribe/warp-scribe"),
    };
    let probe = start_probe_with(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        core,
        Some(environment),
        MainSection::History,
        false,
    );
    let main = main_window(&probe, cx).expect("main window opens");
    let restored = cx
        .update_window(main, |_, window, _| window.window_bounds())
        .expect("window bounds readable");
    let WindowBounds::Windowed(bounds) = restored else {
        panic!("the restored window is windowed, got {restored:?}");
    };
    assert_eq!(bounds.origin.x, px(40.));
    assert_eq!(bounds.origin.y, px(50.));
    assert_eq!(bounds.size.width, px(900.));
    assert_eq!(bounds.size.height, px(700.));

    // The first start with start_at_login true writes the quoted autostart
    // entry for the running executable (login launches with --background).
    let entry = home.path().join(".config/autostart/warp-scribe.desktop");
    #[cfg(not(windows))]
    {
        let contents = std::fs::read_to_string(&entry).expect("autostart entry created");
        assert!(contents.contains("Exec=\"/opt/Warp Scribe/warp-scribe\" --background"));
        assert!(contents.contains("StartupWMClass=warp-scribe"));
    }
    // Windows autostart is the per-user registry Run value. A headless probe
    // never opts into the real registry (production main does), and no XDG
    // entry is written either; the window-box persistence below is shared.
    #[cfg(windows)]
    assert!(
        !entry.exists(),
        "headless Windows probe writes no XDG autostart entry"
    );

    // Resize; the next pump persists the new box and keeps the unknown key.
    cx.update_window(main, |_, window, _| {
        window.resize(size(px(1000.), px(720.)));
    })
    .expect("resize");
    pump(cx);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(raw["future_knob"], true, "unknown keys survive the save");
    assert_eq!(raw["window_box"]["w"], 1000);
    assert_eq!(raw["window_box"]["h"], 720);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.settings().window_box),
        Some(WindowBox {
            x: raw["window_box"]["x"].as_i64().unwrap() as i32,
            y: raw["window_box"]["y"].as_i64().unwrap() as i32,
            w: 1000,
            h: 720
        })
    );
    let calls = probe.core.window_box_calls();
    assert_eq!(calls.len(), 1, "one window-box write through the core seam");
    assert!(calls[0].is_some_and(|boxed| boxed.w == 1000 && boxed.h == 720));
}

#[gpui_kit::gpui::test]
fn window_box_saves_through_the_core_and_adopts_the_fresh_snapshot(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (paths, settings_file) = write_settings(
        home.path(),
        r#"{"schema_version":1,"future_knob":true,"reduce_motion":false,"window_box":{"x":40,"y":50,"w":900,"h":700}}"#,
    );
    let (settings, _) = Settings::load(&settings_file).expect("settings load");
    let core = FakeCore::new();
    core.set_persist_window_box(true);
    core.set_settings_snapshot(SettingsSnapshot::new(&settings, &settings_file, false));
    let environment = HostEnvironment {
        env: scratch_env(home.path()),
        paths: paths.clone(),
        executable: PathBuf::from("/opt/Warp Scribe/warp-scribe"),
    };
    let probe = start_probe_with(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        core,
        Some(environment),
        MainSection::History,
        false,
    );
    let main = main_window(&probe, cx).expect("main window opens");
    // Simulate a CLI settings update that has reached the core (and its file)
    // but not yet the host cache: the window-box response must carry the
    // fresh snapshot so saving the box cannot revert `reduce_motion`.
    let fresh = Settings {
        reduce_motion: true,
        ..settings.clone()
    };
    fresh.save(&settings_file).expect("CLI settings write");
    probe
        .core
        .set_settings_snapshot(SettingsSnapshot::new(&fresh, &settings_file, false));
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.settings().reduce_motion)
    );

    cx.update_window(main, |_, window, _| {
        window.resize(size(px(1000.), px(720.)));
    })
    .expect("resize");
    pump(cx);

    let host_settings = probe.host.read_with(cx, |host, _| host.settings().clone());
    assert!(host_settings.reduce_motion, "fresh snapshot is adopted");
    assert_eq!(
        host_settings.window_box,
        Some(WindowBox {
            x: 40,
            y: 50,
            w: 1000,
            h: 720
        })
    );
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(
        raw["future_knob"], true,
        "unknown keys survive the core write"
    );
    assert_eq!(raw["reduce_motion"], true, "CLI change is not overwritten");
    assert_eq!(raw["window_box"]["w"], 1000);
    let calls = probe.core.window_box_calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].is_some_and(|boxed| boxed.w == 1000 && boxed.h == 720));
    let cached = probe
        .host
        .read_with(cx, |host, _| host.settings_snapshot().cloned())
        .expect("cached snapshot");
    assert!(cached.settings.reduce_motion);
    assert_eq!(cached.settings.window_box, host_settings.window_box);
}

#[gpui_kit::gpui::test]
fn a_missing_or_off_screen_box_opens_centred_at_the_default_size(cx: &mut TestAppContext) {
    for window_box in [
        None,
        Some(WindowBox {
            x: 60_000,
            y: 60_000,
            w: 1200,
            h: 800,
        }),
    ] {
        let core = FakeCore::new();
        let settings = Settings {
            window_box,
            ..Settings::default()
        };
        core.set_settings_snapshot(snapshot_of(&settings));
        let probe = start_probe(
            cx,
            Launch::default(),
            OverlayPolicy::WaylandLayerShell,
            core,
        );
        let main = main_window(&probe, cx).expect("main window opens");
        let got = cx
            .update_window(main, |_, window, _| window.window_bounds())
            .unwrap();
        let WindowBounds::Windowed(bounds) = got else {
            panic!("default window is windowed: {got:?}");
        };
        let expected = cx.update(|cx| Bounds::centered(None, size(px(1500.), px(960.)), cx));
        assert_eq!(bounds.size.width, expected.size.width, "default width");
        assert_eq!(bounds.size.height, expected.size.height, "default height");
        assert_eq!(bounds.origin.x, expected.origin.x, "centred");
        assert_eq!(bounds.origin.y, expected.origin.y, "centred");
        // Each probe is a fresh scratch host; close so the shared test app
        // does not keep the old window alive across the loop.
        probe.host.update(cx, |host, cx| host.quit(cx));
        cx.run_until_parked();
    }
}

// ---- T23: live settings, autostart, close-to-tray, tray actions --------

#[gpui_kit::gpui::test]
fn autostart_and_close_to_tray_follow_live_settings(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let environment = scratch_environment(home.path(), "/opt/Warp Scribe/warp-scribe");
    let core = FakeCore::new();
    let probe = start_probe_with(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        core,
        Some(environment),
        MainSection::History,
        false,
    );
    assert!(main_window(&probe, cx).is_some());
    let entry = home.path().join(".config/autostart/warp-scribe.desktop");
    // Linux headless probes exercise the real XDG entry under the injected
    // scratch HOME. Windows autostart is the per-user registry Run value; the
    // headless host deliberately never opts into the real registry (the
    // shipped GUI does in main), so the live toggle is checked through the host
    // settings cache and by proving no XDG or scratch file appears. The real
    // registry registration is an owner-assisted/live Windows check.
    #[cfg(not(windows))]
    assert!(
        entry.is_file(),
        "start_at_login=true creates the entry on first run"
    );
    #[cfg(windows)]
    assert!(
        !entry.exists(),
        "headless Windows host must not write an XDG autostart entry"
    );

    // Turning start_at_login off removes the file live.
    let off = Settings {
        start_at_login: false,
        ..Settings::default()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&off)));
    pump(cx);
    assert!(
        !entry.exists(),
        "start_at_login=false leaves no autostart entry behind"
    );
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.settings().start_at_login)
    );

    // Turning it back on recreates the quoted entry.
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(
            &Settings::default(),
        )));
    pump(cx);
    #[cfg(not(windows))]
    assert_eq!(
        std::fs::read_to_string(&entry).unwrap(),
        warp_scribe_core::autostart::desktop_entry(std::path::Path::new(
            "/opt/Warp Scribe/warp-scribe"
        ))
    );
    #[cfg(windows)]
    {
        assert!(
            !entry.exists(),
            "headless Windows host still writes no XDG entry when toggled on"
        );
        assert!(
            probe
                .host
                .read_with(cx, |host, _| host.settings().start_at_login),
            "the live start_at_login value still reaches the host cache"
        );
    }

    // close_to_tray defaults true: closing keeps the host/core alive; a live
    // settings change to false makes the next close take the explicit quit.
    probe.host.update(cx, |host, cx| host.close_main(cx));
    cx.run_until_parked();
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 0);

    probe.events.send(HostEvent::Open).unwrap();
    pump(cx);
    let off = Settings {
        close_to_tray: false,
        ..Settings::default()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&off)));
    pump(cx);
    let main = main_window(&probe, cx).expect("reopened window");
    // An external close (compositor close button) arrives as WindowClosed;
    // with close_to_tray off it takes the explicit quit path.
    probe
        .events
        .send(HostEvent::WindowClosed(main.window_id()))
        .unwrap();
    pump(cx);
    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert_eq!(probe.core.shutdowns(), 1);
}

#[gpui_kit::gpui::test]
fn settings_apply_and_rejection_update_the_host_cache_and_are_exposed(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        FakeCore::new(),
    );
    probe.host.update(cx, |host, _| {
        host.apply_settings(BTreeMap::from([(
            "close_to_tray".to_string(),
            "false".to_string(),
        )]));
    });
    assert_eq!(
        probe.core.settings_changes(),
        vec![BTreeMap::from([(
            "close_to_tray".to_string(),
            "false".to_string()
        )])]
    );

    let off = Settings {
        close_to_tray: false,
        ..Settings::default()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsApplied(SettingsApplyResult {
            ok: true,
            error: None,
            note: Some("saved and applied".into()),
            snapshot: Some(snapshot_of(&off)),
        }));
    pump(cx);
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.settings().close_to_tray)
    );
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.settings_notice().map(str::to_string)),
        Some("saved and applied".to_string())
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.settings_error().is_none())
    );

    // A rejected change leaves the running settings untouched and exposes
    // the core's error for T30's inline message.
    probe
        .core
        .push_update(CoreUpdate::SettingsApplied(SettingsApplyResult {
            ok: false,
            error: Some("close_to_tray must be a boolean".into()),
            note: None,
            snapshot: None,
        }));
    pump(cx);
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.settings().close_to_tray)
    );
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.settings_error().map(str::to_string)),
        Some("close_to_tray must be a boolean".to_string())
    );
}

#[gpui_kit::gpui::test]
fn tray_retry_resume_and_section_rows_reach_the_core_and_the_window(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    core.set_snapshot(CoreSnapshot {
        retry_available: true,
        held_players: vec![HeldPlayer {
            identity: "Spotify".into(),
            mode: "paused".into(),
        }],
        ..Default::default()
    });
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    assert!(probe.host.read_with(cx, |host, _| host.retry_available()));
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.held_players().to_vec()),
        vec![HeldPlayer {
            identity: "Spotify".into(),
            mode: "paused".into()
        }]
    );

    probe.events.send(HostEvent::RetryLast).unwrap();
    probe.events.send(HostEvent::MediaResume).unwrap();
    pump(cx);
    assert_eq!(probe.core.retries(), 1);
    assert_eq!(probe.core.media_resumes(), 1);

    probe.events.send(HostEvent::OpenSettings).unwrap();
    pump(cx);
    assert!(main_window(&probe, cx).is_some());
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::Settings
    );
    // A second open request raises the same window rather than opening a
    // second one.
    probe.events.send(HostEvent::Open).unwrap();
    pump(cx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    probe.events.send(HostEvent::OpenHistory).unwrap();
    pump(cx);
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.section()),
        MainSection::History
    );
}

// ---- T24: overlay state language, bands, timings and settings ----------

#[gpui_kit::gpui::test]
fn the_overlay_view_renders_listening_partial_and_thirteen_bands(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    probe
        .core
        .push_update(CoreUpdate::Partial(Some("…merhaba".into())));
    probe.core.push_update(CoreUpdate::Level(LevelFrame {
        level: 0.8,
        bands: [0.7; 13],
    }));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    let overlay = overlay_window(&probe, cx).expect("listening shows the overlay");
    let view = VisualTestContext::from_window(overlay, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay").is_some());
    assert!(view.debug_bounds("scribe-overlay-heading").is_some());
    assert!(view.debug_bounds("scribe-overlay-detail").is_some());
    assert!(view.debug_bounds("scribe-overlay-bands").is_some());
    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("the overlay card is drawn");
    assert_eq!(card.size.width, px(OVERLAY_CARD_WIDTH));
    assert_eq!(card.size.height, px(OVERLAY_CARD_HEIGHT));
    let band_selectors = [
        "scribe-overlay-band-0",
        "scribe-overlay-band-1",
        "scribe-overlay-band-2",
        "scribe-overlay-band-3",
        "scribe-overlay-band-4",
        "scribe-overlay-band-5",
        "scribe-overlay-band-6",
        "scribe-overlay-band-7",
        "scribe-overlay-band-8",
        "scribe-overlay-band-9",
        "scribe-overlay-band-10",
        "scribe-overlay-band-11",
        "scribe-overlay-band-12",
    ];
    for selector in band_selectors {
        assert!(view.debug_bounds(selector).is_some(), "{selector} is drawn");
    }
}

#[gpui_kit::gpui::test]
fn the_live_detail_uses_the_larger_title_size_and_bands_sit_in_the_header(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    probe
        .core
        .push_update(CoreUpdate::Partial(Some("…merhaba".into())));
    probe.core.push_update(CoreUpdate::Level(LevelFrame {
        level: 0.8,
        bands: [0.7; 13],
    }));
    pump(cx);
    let overlay = overlay_window(&probe, cx).expect("listening shows the overlay");
    let view = VisualTestContext::from_window(overlay, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("the overlay card is drawn");
    let detail = view
        .debug_bounds("scribe-overlay-detail")
        .expect("the live detail is drawn");
    let bands = view
        .debug_bounds("scribe-overlay-bands")
        .expect("the bands are drawn");

    assert_eq!(card.size.width, px(OVERLAY_CARD_WIDTH));
    assert_eq!(card.size.height, px(OVERLAY_CARD_HEIGHT));
    let heading = view
        .debug_bounds("scribe-overlay-heading")
        .expect("the Listening heading is drawn");
    assert!(
        detail.size.height > px(22.),
        "the live text uses the larger title step: {detail:?}"
    );
    assert!(
        detail.size.width > px(380.),
        "the live text uses the card's content width: {detail:?}"
    );
    assert!(
        detail.origin.y + detail.size.height <= card.origin.y + card.size.height,
        "the live text stays inside the card: detail={detail:?} card={card:?}"
    );
    assert!(
        bands.origin.y + bands.size.height <= detail.origin.y,
        "the bands sit in the heading row above the live text: bands={bands:?} detail={detail:?}"
    );
    for (name, bounds) in [("heading", heading), ("bands", bands), ("detail", detail)] {
        assert!(
            bounds.origin.x >= card.origin.x
                && bounds.origin.x + bounds.size.width <= card.origin.x + card.size.width,
            "{name} stays inside the card horizontally: {name}={bounds:?} card={card:?}"
        );
        assert!(
            bounds.origin.y >= card.origin.y
                && bounds.origin.y + bounds.size.height <= card.origin.y + card.size.height,
            "{name} stays inside the card vertically: {name}={bounds:?} card={card:?}"
        );
    }
}

#[gpui_kit::gpui::test]
fn the_batch_overlay_is_a_compact_pill_with_only_the_glyph_and_bands(cx: &mut TestAppContext) {
    let settings = Settings {
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    probe.core.push_update(CoreUpdate::Level(LevelFrame {
        level: 0.8,
        bands: [0.7; 13],
    }));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    let overlay = overlay_window(&probe, cx).expect("listening shows the overlay");
    let view = VisualTestContext::from_window(overlay, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("the overlay card is drawn");
    assert_eq!(card.size.width, px(OVERLAY_BATCH_CARD_WIDTH));
    assert_eq!(
        card.size.height,
        px(OVERLAY_BATCH_CARD_HEIGHT),
        "batch listening is a compact single-line pill"
    );
    assert!(
        view.debug_bounds("scribe-overlay-heading").is_none(),
        "batch mode removes the heading text"
    );
    assert!(
        view.debug_bounds("scribe-overlay-detail").is_none(),
        "batch mode removes the detail text"
    );
    let bands = view
        .debug_bounds("scribe-overlay-bands")
        .expect("the bands are drawn");
    let glyph = view
        .debug_bounds("scribe-overlay-glyph")
        .expect("the microphone glyph is drawn");
    assert!(
        glyph.origin.y < bands.origin.y + bands.size.height
            && bands.origin.y < glyph.origin.y + glyph.size.height,
        "the glyph and bands share the single row: glyph={glyph:?} bands={bands:?}"
    );
    assert!(
        glyph.size.width < px(20.) && glyph.size.height < px(20.),
        "the microphone glyph is smaller than the old 20 px icon: {glyph:?}"
    );
    assert!(
        bands.size.height <= px(BAND_METER_HEIGHT) && bands.size.height < px(28.),
        "the animation meter is shorter than the old 28 px row: {bands:?}"
    );
    let band = view
        .debug_bounds("scribe-overlay-band-0")
        .expect("the first band is drawn");
    assert_eq!(band.size.width, px(BAND_WIDTH));
    assert!(band.size.height <= px(BAND_METER_HEIGHT));
    for (name, bounds) in [("glyph", glyph), ("bands", bands)] {
        assert!(
            bounds.origin.x >= card.origin.x
                && bounds.origin.x + bounds.size.width <= card.origin.x + card.size.width,
            "{name} stays inside the card horizontally: {name}={bounds:?} card={card:?}"
        );
        assert!(
            bounds.origin.y >= card.origin.y
                && bounds.origin.y + bounds.size.height <= card.origin.y + card.size.height,
            "{name} stays inside the card vertically: {name}={bounds:?} card={card:?}"
        );
    }
}

#[gpui_kit::gpui::test]
fn a_batch_error_card_shows_only_the_glyph_and_bands(cx: &mut TestAppContext) {
    let settings = Settings {
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Error {
            message: "W".repeat(200),
        }));
    pump(cx);
    assert!(matches!(mode(&probe, cx), OverlayMode::Error { .. }));
    let overlay = overlay_window(&probe, cx).expect("error shows the overlay");
    let view = VisualTestContext::from_window(overlay, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("the overlay card is drawn");
    assert_eq!(card.size.width, px(OVERLAY_BATCH_CARD_WIDTH));
    assert_eq!(
        card.size.height,
        px(OVERLAY_BATCH_CARD_HEIGHT),
        "a batch error stays the compact single-line pill"
    );
    assert!(
        view.debug_bounds("scribe-overlay-heading").is_none()
            && view.debug_bounds("scribe-overlay-error").is_none()
            && view.debug_bounds("scribe-overlay-detail").is_none(),
        "batch mode draws no heading or error text"
    );
    let glyph = view
        .debug_bounds("scribe-overlay-glyph")
        .expect("the microphone glyph is drawn");
    let bands = view
        .debug_bounds("scribe-overlay-bands")
        .expect("the bands are drawn");
    assert!(
        glyph.origin.y < bands.origin.y + bands.size.height
            && bands.origin.y < glyph.origin.y + glyph.size.height,
        "the glyph and bands share the single row: glyph={glyph:?} bands={bands:?}"
    );
    for (name, bounds) in [("glyph", glyph), ("bands", bands)] {
        assert!(
            bounds.origin.x >= card.origin.x
                && bounds.origin.x + bounds.size.width <= card.origin.x + card.size.width
                && bounds.origin.y >= card.origin.y
                && bounds.origin.y + bounds.size.height <= card.origin.y + card.size.height,
            "{name} stays inside the card: {name}={bounds:?} card={card:?}"
        );
    }
}

#[gpui_kit::gpui::test]
fn the_overlay_watchdog_hides_an_overdue_active_card_until_the_core_reports_again(
    cx: &mut TestAppContext,
) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    probe
        .core
        .push_update(CoreUpdate::Partial(Some("…merhaba".into())));
    probe.core.push_update(CoreUpdate::Level(LevelFrame {
        level: 0.8,
        bands: [0.7; 13],
    }));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    assert!(overlay_window(&probe, cx).is_some());

    // Four seconds alone is not overdue.
    advance(cx, OVERLAY_WATCHDOG - Duration::from_millis(900));
    assert!(
        overlay_window(&probe, cx).is_some(),
        "the card stays while the deadline has not elapsed"
    );
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.overlay_watchdog_tripped())
    );

    // Five seconds without a core report hides the window; the core phase is
    // unchanged.
    advance(cx, Duration::from_millis(1_200));
    assert!(
        overlay_window(&probe, cx).is_none(),
        "the watchdog hides the overdue active card"
    );
    assert_eq!(
        mode(&probe, cx),
        OverlayMode::Listening,
        "watching the deadline does not fake a phase change"
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_watchdog_tripped())
    );

    // The first fresh report clears the watchdog and maps the card again.
    probe.core.push_update(CoreUpdate::Heartbeat);
    pump(cx);
    assert!(
        overlay_window(&probe, cx).is_some(),
        "a fresh core report brings the active card back"
    );
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.overlay_watchdog_tripped())
    );
}

#[gpui_kit::gpui::test]
fn quiet_recording_heartbeats_keep_the_active_overlay_alive(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    probe
        .core
        .push_update(CoreUpdate::Partial(Some("…merhaba".into())));
    pump(cx);
    // Four beats across more than five seconds: no gap reaches the watchdog.
    for beat in 0..4 {
        advance(cx, Duration::from_millis(2_000));
        assert!(
            overlay_window(&probe, cx).is_some(),
            "beat {beat}: heartbeats keep a quiet live card visible"
        );
        probe.core.push_update(CoreUpdate::Heartbeat);
        pump(cx);
        assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    }
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.overlay_watchdog_tripped())
    );
}

#[gpui_kit::gpui::test]
fn a_long_overlay_detail_clamps_to_two_lines_inside_the_card(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Error {
            message: "W".repeat(200),
        }));
    pump(cx);
    let overlay = overlay_window(&probe, cx).expect("error shows the overlay");
    let view = VisualTestContext::from_window(overlay, cx).into_mut();
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("the overlay card is drawn");
    let detail = view
        .debug_bounds("scribe-overlay-error")
        .expect("the error detail is drawn");
    assert!(
        detail.size.height > px(35.),
        "a long detail wraps to two lines: {detail:?}"
    );
    assert!(
        detail.origin.y + detail.size.height <= card.origin.y + card.size.height,
        "the clamped detail stays inside the card: detail={detail:?} card={card:?}"
    );
}

#[gpui_kit::gpui::test]
fn the_overlay_is_a_raw_layer_view_without_the_kit_root(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    let overlay = overlay_window(&probe, cx).expect("recording shows the overlay");
    let kit_root = overlay
        .update(cx, |_, window, _| window.root::<gpui_kit::base::Root>())
        .expect("the overlay window is open");
    assert!(
        matches!(kit_root, Some(None)),
        "the overlay must not be wrapped in gpui-kit's base::Root: its WindowState paints an opaque window background and border"
    );
    let view_root = overlay
        .update(cx, |_, window, _| window.root::<OverlayView>())
        .expect("the overlay window is open");
    assert!(
        matches!(view_root, Some(Some(_))),
        "the overlay view itself is the layer window's root"
    );
}

#[gpui_kit::gpui::test]
fn overlay_bands_interpolate_for_motion_and_snap_with_reduce_motion(cx: &mut TestAppContext) {
    let settings = Settings::default();
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);

    probe.core.push_update(CoreUpdate::Level(LevelFrame {
        level: 0.9,
        bands: [0.8; 13],
    }));
    pump(cx);
    let first = probe.host.read_with(cx, |host, _| host.displayed_bands());
    assert!(
        first[0] > 0.0 && first[0] < 0.8,
        "motion eases toward the real frame: {}",
        first[0]
    );
    assert_eq!(probe.host.read_with(cx, |host, _| host.level()), 0.9);
    pump(cx);
    let second = probe.host.read_with(cx, |host, _| host.displayed_bands());
    assert!(
        second[0] > first[0] && second[0] <= 0.8,
        "the meter keeps moving toward the frame"
    );

    // Reduce motion, changed live, snaps the display to the latest real
    // frame instead of animating toward it.
    let reduced = Settings {
        reduce_motion: true,
        ..settings.clone()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&reduced)));
    pump(cx);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.displayed_bands()[0]),
        0.8
    );
    probe.core.push_update(CoreUpdate::Level(LevelFrame {
        level: 0.4,
        bands: [0.25; 13],
    }));
    pump(cx);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.displayed_bands()[0]),
        0.25,
        "reduce-motion shows the new frame without easing"
    );
}

#[gpui_kit::gpui::test]
fn transcribing_has_a_separate_animated_dots_meter_and_respects_reduce_motion(
    cx: &mut TestAppContext,
) {
    let settings = Settings::default();
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);

    probe.core.set_phase(Phase::Finalising);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Transcribing);
    let overlay = overlay_window(&probe, cx).expect("transcribing keeps the overlay");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));

    assert!(
        view.debug_bounds("scribe-overlay-transcribing").is_some(),
        "the separate transcribing animation is drawn"
    );
    let dot_selectors: [&str; TRANSCRIBING_DOT_COUNT] = [
        "scribe-overlay-transcribing-dot-0",
        "scribe-overlay-transcribing-dot-1",
        "scribe-overlay-transcribing-dot-2",
        "scribe-overlay-transcribing-dot-3",
        "scribe-overlay-transcribing-dot-4",
    ];
    for selector in dot_selectors {
        assert!(view.debug_bounds(selector).is_some(), "{selector} is drawn");
    }
    assert!(
        view.debug_bounds("scribe-overlay-bands").is_none(),
        "the listening meter is not shown while transcribing"
    );
    let first = probe.host.read_with(cx, |host, _| host.displayed_bands());
    assert!(
        first.iter().any(|band| *band > 0.1),
        "the transcribing animation starts from an indeterminate non-zero frame"
    );
    pump(cx);
    let second = probe.host.read_with(cx, |host, _| host.displayed_bands());
    assert_ne!(
        first, second,
        "the transcribing animation advances without new audio levels"
    );

    // Reduce motion freezes the same non-zero animation frame.
    let reduced = Settings {
        reduce_motion: true,
        ..settings
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&reduced)));
    pump(cx);
    let reduced_first = probe.host.read_with(cx, |host, _| host.displayed_bands());
    assert!(reduced_first.iter().any(|band| *band > 0.1));
    pump(cx);
    let reduced_second = probe.host.read_with(cx, |host, _| host.displayed_bands());
    assert_eq!(
        reduced_first, reduced_second,
        "reduce_motion shows a static transcribing frame"
    );
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-transcribing").is_some());
}

#[gpui_kit::gpui::test]
fn delivered_takes_choose_done_or_copied_from_last_outcome_and_dismiss(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert!(overlay_window(&probe, cx).is_some());

    // Committed: the delivered callback waits for idle, then reads
    // last_outcome=committed and shows Done.
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Delivered));
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        last_outcome: Some(InsertOutcome::Committed),
        last_transcript: Some("hello".into()),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Done);
    assert!(overlay_window(&probe, cx).is_some());
    advance(cx, Duration::from_millis(DONE_MS + 100));
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    // Copied: the same delivered callback reads last_outcome=copied.
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Delivered));
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        last_outcome: Some(InsertOutcome::Copied),
        last_transcript: Some("hello".into()),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Copied);
    assert!(overlay_window(&probe, cx).is_some());
    advance(cx, Duration::from_millis(COPIED_MS + 100));
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());
}

#[gpui_kit::gpui::test]
fn overlay_mode_keeps_the_microphone_visible_at_startup_idle_and_after_cancel(
    cx: &mut TestAppContext,
) {
    let overlay_settings = Settings {
        inject: InjectMode::Overlay,
        overlay_collapse_secs: 2,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&overlay_settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        None
    );
    let overlay = overlay_window(&probe, cx).expect("overlay mic is shown at startup");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let mic = view
        .debug_bounds("scribe-overlay-mic")
        .expect("standby mic draws");
    assert!(view.debug_bounds("scribe-overlay-result-text").is_none());
    assert!(
        view.debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );
    assert!(probe.core.commands().is_empty());

    // Hover on the standby microphone neither opens a card nor starts a take.
    view.simulate_mouse_move(
        mic.center(),
        None::<gpui::MouseButton>,
        Modifiers::default(),
    );
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(probe.core.commands().is_empty());

    // Dragging moves the standby microphone without starting dictation.
    let start = mic.center();
    let origin_before = view.update(|window, _| window.bounds().origin);
    let moved = Point {
        x: start.x + px(8.),
        y: start.y,
    };
    view.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked();
    view.simulate_mouse_move(moved, Some(gpui::MouseButton::Left), Modifiers::default());
    view.run_until_parked();
    let dragged = probe
        .host
        .read_with(cx, |host, _| host.overlay_anchor())
        .expect("idle mic drag records an anchor");
    assert!((dragged.x - (origin_before.x.as_f32() + 8.0 + OVERLAY_MIC_WIDTH / 2.0)).abs() < 0.01);
    view.simulate_mouse_up(moved, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        Some(dragged)
    );
    assert!(probe.core.commands().is_empty());

    // A still click on the standby microphone asks for exactly one new take.
    click(&mut view, "scribe-overlay-mic");
    assert_eq!(probe.core.commands(), vec![CoreCommand::Toggle]);
    click(&mut view, "scribe-overlay-mic");
    assert_eq!(
        probe.core.commands(),
        vec![CoreCommand::Toggle],
        "the pending guard stops a double click"
    );

    // The real core starts the take: the mic becomes the click-through
    // listening card at the same dragged anchor.
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        Some(dragged)
    );

    // A take ending without a result (for example a cancelled connecting
    // attempt) returns to the standby mic, not to an empty hidden overlay.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert!(overlay_window(&probe, cx).is_some());

    // Leaving overlay injection hides the microphone; selecting overlay
    // again brings it back immediately while the core is idle.
    let clipboard_settings = Settings {
        inject: InjectMode::Clipboard,
        ..overlay_settings.clone()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(
            &clipboard_settings,
        )));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&overlay_settings)));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    let overlay = overlay_window(&probe, cx).expect("reselecting overlay shows the mic");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());

    // show_popup=false hides the mic but keeps the overlay standby state so
    // enabling popups again restores it without another settings change.
    let no_popup = Settings {
        show_popup: false,
        ..overlay_settings.clone()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&no_popup)));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(overlay_window(&probe, cx).is_none());
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&overlay_settings)));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(overlay_window(&probe, cx).is_some());
}

#[gpui_kit::gpui::test]
fn overlay_mode_result_card_collapses_expands_copies_and_starts_a_new_take(
    cx: &mut TestAppContext,
) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        overlay_collapse_secs: 2,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );

    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert!(overlay_window(&probe, cx).is_some());

    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Delivered));
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        last_outcome: Some(InsertOutcome::Copied),
        last_transcript: Some("hello overlay result".into()),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::OverlayResult);
    assert_eq!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_result_text().map(str::to_string)),
        Some("hello overlay result".into())
    );
    assert!(!probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    let overlay = overlay_window(&probe, cx).expect("overlay mode keeps the result card");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-result-text").is_some());
    assert!(view.debug_bounds("scribe-overlay-copy").is_some());
    assert!(view.debug_bounds("scribe-overlay-new-dictation").is_some());
    assert!(view.debug_bounds("scribe-overlay-mic").is_none());

    // After the configured timeout the card is only the microphone button.
    advance(cx, Duration::from_millis(2_100));
    assert_eq!(mode(&probe, cx), OverlayMode::OverlayResult);
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());
    assert!(view.debug_bounds("scribe-overlay-result-text").is_none());
    assert!(view.debug_bounds("scribe-overlay-copy").is_none());

    // Hovering the collapsed microphone never opens the card.
    let mic_bounds = view.debug_bounds("scribe-overlay-mic").expect("mic draws");
    view.simulate_mouse_move(
        mic_bounds.center(),
        None::<gpui::MouseButton>,
        Modifiers::default(),
    );
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert!(view.debug_bounds("scribe-overlay-result-text").is_none());
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());

    // A click on the microphone expands it again without discarding the
    // result. It does not start a new dictation by itself.
    let toggles_before = probe
        .core
        .commands()
        .iter()
        .filter(|command| **command == CoreCommand::Toggle)
        .count();
    click(&mut view, "scribe-overlay-mic");
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(!probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert!(view.debug_bounds("scribe-overlay-result-text").is_some());
    assert!(view.debug_bounds("scribe-overlay-new-dictation").is_some());
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::Toggle)
            .count(),
        toggles_before,
        "opening the collapsed card is a click, not a new recording"
    );

    // Copy writes the transcript to the clipboard again.
    let copy_bounds = view
        .debug_bounds("scribe-overlay-copy")
        .expect("copy button draws");
    view.simulate_mouse_move(
        copy_bounds.center(),
        None::<gpui::MouseButton>,
        Modifiers::default(),
    );
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    click(&mut view, "scribe-overlay-copy");
    assert_eq!(
        view.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("hello overlay result")
    );

    // Hover does not keep the card open or collapse it early; the click reset
    // the configured timeout, and expiry alone collapses it again.
    advance(cx, Duration::from_millis(1_500));
    assert!(!probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    advance(cx, Duration::from_millis(700));
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());
    assert!(view.debug_bounds("scribe-overlay-result-text").is_none());

    // New dictation asks the core for exactly one new take; a second click
    // before the core leaves Idle is guarded.
    click(&mut view, "scribe-overlay-mic");
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(!probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::Toggle)
            .count(),
        toggles_before
    );
    click(&mut view, "scribe-overlay-new-dictation");
    let toggles_before = probe
        .core
        .commands()
        .iter()
        .filter(|command| **command == CoreCommand::Toggle)
        .count();
    assert_eq!(toggles_before, 1, "New dictation requests one new take");
    click(&mut view, "scribe-overlay-new-dictation");
    let toggles_after = probe
        .core
        .commands()
        .iter()
        .filter(|command| **command == CoreCommand::Toggle)
        .count();
    assert_eq!(toggles_after, toggles_before, "the second click is guarded");

    // A fresh take clears the result; its next result can be restarted from
    // the expanded New dictation button too.
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Delivered));
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        last_outcome: Some(InsertOutcome::Copied),
        last_transcript: Some("second result".into()),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::OverlayResult);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    click(&mut view, "scribe-overlay-new-dictation");
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::Toggle)
            .count(),
        toggles_after + 1
    );
}

#[gpui_kit::gpui::test]
fn overlay_error_new_dictation_and_mic_buttons_start_a_new_take(cx: &mut TestAppContext) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        overlay_collapse_secs: 2,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );

    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("clipboard copy failed".into()),
        ..Default::default()
    });
    pump(cx);
    assert!(matches!(mode(&probe, cx), OverlayMode::Error { .. }));
    let overlay = overlay_window(&probe, cx).expect("an overlay error card is interactive");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-new-dictation").is_some());
    let toggles = |probe: &Probe| {
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::Toggle)
            .count()
    };
    assert_eq!(toggles(&probe), 0);

    // A failed take rests in Phase::Error; its New dictation action must be
    // accepted, with the pending guard still stopping a double click.
    click(&mut view, "scribe-overlay-new-dictation");
    assert_eq!(toggles(&probe), 1);
    click(&mut view, "scribe-overlay-new-dictation");
    assert_eq!(toggles(&probe), 1, "the second click is guarded");

    // If that retry fails again while staying in Error, the pending guard is
    // cleared immediately rather than swallowing the next click for a second.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("clipboard copy failed again".into()),
        ..Default::default()
    });
    pump(cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    click(&mut view, "scribe-overlay-new-dictation");
    assert_eq!(toggles(&probe), 2);

    // After the pending guard and collapse timeout the microphone opens the
    // error card without starting a take; its New dictation button still
    // sends the same single Toggle command.
    advance(cx, Duration::from_millis(1_100));
    advance(cx, Duration::from_millis(1_000));
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());
    click(&mut view, "scribe-overlay-mic");
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(!probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(toggles(&probe), 2);
    assert!(view.debug_bounds("scribe-overlay-new-dictation").is_some());
    click(&mut view, "scribe-overlay-new-dictation");
    assert_eq!(toggles(&probe), 3);
}

#[gpui_kit::gpui::test]
fn overlay_fast_single_event_drag_moves_the_microphone_without_starting_dictation(
    cx: &mut TestAppContext,
) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        overlay_collapse_secs: 2,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    pump(cx);
    let overlay = overlay_window(&probe, cx).expect("standby microphone is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let mic = view
        .debug_bounds("scribe-overlay-mic")
        .expect("standby microphone draws");
    assert_eq!(
        (mic.size.width.as_f32(), mic.size.height.as_f32()),
        (64.0, 64.0)
    );
    let start = mic.center();
    let origin_before = view.update(|window, _| window.bounds().origin);
    // A single large move that lands far outside the old window rectangle,
    // immediately followed by release: no intermediate hovered move events.
    let far = Point {
        x: start.x - px(173.),
        y: start.y - px(121.),
    };
    view.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked();
    view.simulate_mouse_move(far, Some(gpui::MouseButton::Left), Modifiers::default());
    view.simulate_mouse_up(far, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let dragged = probe
        .host
        .read_with(cx, |host, _| host.overlay_anchor())
        .expect("the single fast fling records its drop anchor");
    assert!(
        (dragged.x - (origin_before.x.as_f32() - 173.0 + OVERLAY_MIC_WIDTH / 2.0)).abs() < 0.01,
        "fast horizontal drag reaches the pointer drop point: {dragged:?}"
    );
    assert!(
        (dragged.y - (origin_before.y.as_f32() - 121.0 + OVERLAY_MIC_HEIGHT)).abs() < 0.01,
        "fast vertical drag reaches the pointer drop point: {dragged:?}"
    );
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(
        probe.core.commands().is_empty(),
        "a fast drag is never mistaken for a click that starts dictation"
    );
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());
    assert!(
        view.debug_bounds("scribe-overlay-cancel-dictation")
            .is_none()
    );
}

#[gpui_kit::gpui::test]
fn overlay_mic_drag_moves_the_anchor_without_opening_or_starting_dictation(
    cx: &mut TestAppContext,
) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        overlay_collapse_secs: 2,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Delivered));
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        last_outcome: Some(InsertOutcome::Copied),
        last_transcript: Some("draggable microphone".into()),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::OverlayResult);
    advance(cx, Duration::from_millis(2_100));
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        None
    );

    let overlay = overlay_window(&probe, cx).expect("collapsed mic has a window");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let start = view
        .debug_bounds("scribe-overlay-mic")
        .expect("mic draws")
        .center();
    let origin_before = view.update(|window, _| window.bounds().origin);
    let moved = Point {
        x: start.x + px(8.),
        y: start.y,
    };

    // Press, move past the drag threshold and release: the microphone stays
    // collapsed at a new anchor, never opens the card and sends no command.
    view.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked();
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        None
    );
    view.simulate_mouse_move(moved, Some(gpui::MouseButton::Left), Modifiers::default());
    view.run_until_parked();
    let dragged = probe
        .host
        .read_with(cx, |host, _| host.overlay_anchor())
        .expect("movement past the threshold records a dragged anchor");
    assert!((dragged.x - (origin_before.x.as_f32() + 8.0 + OVERLAY_MIC_WIDTH / 2.0)).abs() < 0.01);
    assert!((dragged.y - (origin_before.y.as_f32() + OVERLAY_MIC_HEIGHT)).abs() < 0.01);
    view.simulate_mouse_up(moved, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        Some(dragged)
    );
    assert!(view.debug_bounds("scribe-overlay-mic").is_some());
    assert!(view.debug_bounds("scribe-overlay-result-text").is_none());
    assert!(probe.core.commands().is_empty());

    // Moving the pointer over the dropped microphone still does not open it.
    view.simulate_mouse_move(moved, None::<gpui::MouseButton>, Modifiers::default());
    view.run_until_parked();
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));

    // A still click after the drag opens the result card at the same anchor.
    click(&mut view, "scribe-overlay-mic");
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(!probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        Some(dragged)
    );
    assert!(view.debug_bounds("scribe-overlay-result-text").is_some());
    assert!(probe.core.commands().is_empty());

    // The collapse timer starts again from the opening click and keeps the
    // dragged anchor when the card shrinks back to the microphone.
    advance(cx, Duration::from_millis(2_100));
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.overlay_anchor()),
        Some(dragged)
    );
}

#[gpui_kit::gpui::test]
fn overlay_dictation_shows_cancel_x_for_cloud_and_it_returns_to_the_microphone(
    cx: &mut TestAppContext,
) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    let overlay = overlay_window(&probe, cx).expect("overlay listening card is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let bands = view
        .debug_bounds("scribe-overlay-bands")
        .expect("listening bands draw");
    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("listening card draws");
    let cancel = view
        .debug_bounds("scribe-overlay-cancel-dictation")
        .expect("overlay dictation card has an X with the cloud engine too");
    assert!(
        view.debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );
    assert!(cancel.origin.x > bands.origin.x + bands.size.width);
    assert!(cancel.origin.x + cancel.size.width <= card.origin.x + card.size.width);
    assert!(cancel.origin.x > card.origin.x + card.size.width / 2.0);

    click(&mut view, "scribe-overlay-cancel-dictation");
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::CancelDictation)
            .count(),
        1
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_cancel_pending())
    );
    click(&mut view, "scribe-overlay-cancel-dictation");
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::CancelDictation)
            .count(),
        1,
        "the pending guard stops a duplicate cancel click"
    );
    assert!(!probe.core.commands().contains(&CoreCommand::Stop));
    assert!(!probe.core.commands().contains(&CoreCommand::Toggle));

    // The core answers by returning directly to Idle; the overlay shrinks
    // back to its persistent standby microphone.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.overlay_cancel_pending())
    );
    let idle = overlay_window(&probe, cx).expect("microphone remains visible after cancel");
    let mut idle_view = VisualTestContext::from_window(idle, cx);
    idle_view.run_until_parked();
    idle_view.update(|window, cx| drop(window.draw(cx)));
    assert!(idle_view.debug_bounds("scribe-overlay-mic").is_some());
    assert!(
        idle_view
            .debug_bounds("scribe-overlay-cancel-dictation")
            .is_none()
    );
    assert!(
        idle_view
            .debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );
}

#[gpui_kit::gpui::test]
fn local_batch_overlay_dictation_widens_its_pill_for_the_cancel_x(cx: &mut TestAppContext) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        engine: Engine::Whisper,
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    pump(cx);
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    let overlay = overlay_window(&probe, cx).expect("local batch listening pill is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("pill draws");
    assert_eq!(card.size.width, px(OVERLAY_BATCH_CANCEL_CARD_WIDTH));
    let glyph = view
        .debug_bounds("scribe-overlay-glyph")
        .expect("glyph draws");
    let cancel = view
        .debug_bounds("scribe-overlay-cancel-dictation")
        .expect("local batch dictation has an X");
    assert!(cancel.origin.x > glyph.origin.x + glyph.size.width);
    assert!(cancel.origin.x + cancel.size.width <= card.origin.x + card.size.width);
    assert!(
        view.debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );

    click(&mut view, "scribe-overlay-cancel-dictation");
    assert_eq!(
        probe.core.commands(),
        vec![CoreCommand::CancelDictation],
        "cancelling while recording must not stop-and-transcribe"
    );
}

#[gpui_kit::gpui::test]
fn non_overlay_dictation_has_no_cancel_x(cx: &mut TestAppContext) {
    let settings = Settings {
        inject: InjectMode::Clipboard,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    let overlay = overlay_window(&probe, cx).expect("normal listening card is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(
        view.debug_bounds("scribe-overlay-cancel-dictation")
            .is_none()
    );
    assert!(
        view.debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );
    assert!(probe.core.commands().is_empty());
}

#[gpui_kit::gpui::test]
fn local_transcribing_card_shows_the_rightmost_cancel_x(cx: &mut TestAppContext) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        engine: Engine::Whisper,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Finalising,
        model: "whisper-medium".into(),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Transcribing);
    let overlay = overlay_window(&probe, cx).expect("transcribing card is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let dots = view
        .debug_bounds("scribe-overlay-transcribing")
        .expect("local transcribing animation draws");
    let cancel = view
        .debug_bounds("scribe-overlay-cancel-transcription")
        .expect("local transcribing card has an X");
    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("card draws");
    assert!(
        cancel.origin.x > dots.origin.x + dots.size.width,
        "the X sits to the right of the transcribing animation"
    );
    assert!(
        cancel.origin.x + cancel.size.width <= card.origin.x + card.size.width,
        "the X stays inside the right edge of the card"
    );
    assert!(cancel.origin.x > card.origin.x + card.size.width / 2.0);

    click(&mut view, "scribe-overlay-cancel-transcription");
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::CancelTranscription)
            .count(),
        1
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_cancel_pending())
    );
    // A double click cannot queue the cancel twice before the core answers.
    click(&mut view, "scribe-overlay-cancel-transcription");
    assert_eq!(
        probe
            .core
            .commands()
            .iter()
            .filter(|command| **command == CoreCommand::CancelTranscription)
            .count(),
        1
    );
    assert!(!probe.core.commands().contains(&CoreCommand::Toggle));

    // The real core replies by entering Idle; the transcribing card is
    // replaced by the persistent standby microphone for overlay mode.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Idle,
        model: "whisper-medium".into(),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::IdleMic);
    assert!(probe.host.read_with(cx, |host, _| host.overlay_collapsed()));
    let idle = overlay_window(&probe, cx).expect("standby microphone stays mapped");
    let mut idle_view = VisualTestContext::from_window(idle, cx);
    idle_view.run_until_parked();
    idle_view.update(|window, cx| drop(window.draw(cx)));
    assert!(idle_view.debug_bounds("scribe-overlay-mic").is_some());
    assert!(
        idle_view
            .debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );
    assert!(
        idle_view
            .debug_bounds("scribe-overlay-result-text")
            .is_none()
    );
    assert!(
        !probe
            .host
            .read_with(cx, |host, _| host.overlay_cancel_pending())
    );
}

#[gpui_kit::gpui::test]
fn local_batch_transcribing_pill_widens_for_the_cancel_x(cx: &mut TestAppContext) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        engine: Engine::Whisper,
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Finalising,
        model: "whisper-medium".into(),
        ..Default::default()
    });
    pump(cx);
    let overlay = overlay_window(&probe, cx).expect("batch transcribing pill is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    let card = view
        .debug_bounds("scribe-overlay-card")
        .expect("pill draws");
    assert_eq!(card.size.width, px(OVERLAY_BATCH_CANCEL_CARD_WIDTH));
    let glyph = view
        .debug_bounds("scribe-overlay-glyph")
        .expect("glyph draws");
    let cancel = view
        .debug_bounds("scribe-overlay-cancel-transcription")
        .expect("batch pill has an X while local transcribing");
    assert!(cancel.origin.x > glyph.origin.x + glyph.size.width);
    assert!(cancel.origin.x + cancel.size.width <= card.origin.x + card.size.width);
    click(&mut view, "scribe-overlay-cancel-transcription");
    assert!(
        probe
            .core
            .commands()
            .contains(&CoreCommand::CancelTranscription)
    );
}

#[gpui_kit::gpui::test]
fn cloud_transcribing_card_has_no_cancel_x(cx: &mut TestAppContext) {
    let settings = Settings {
        inject: InjectMode::Overlay,
        ..Settings::default()
    };
    let core = FakeCore::new();
    core.set_settings_snapshot(snapshot_of(&settings));
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Finalising,
        model: "scribe_v3_live".into(),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Transcribing);
    let overlay = overlay_window(&probe, cx).expect("cloud transcribing card is shown");
    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-overlay-transcribing").is_some());
    assert!(
        view.debug_bounds("scribe-overlay-cancel-transcription")
            .is_none()
    );
    assert!(probe.core.commands().is_empty());
}

#[gpui_kit::gpui::test]
fn no_speech_and_error_cards_use_safe_text_and_the_old_timings(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );

    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::NoSpeech));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::NoSpeech);
    assert!(overlay_window(&probe, cx).is_some());
    advance(cx, Duration::from_millis(NO_SPEECH_MS + 100));
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Error {
            message: "the\n microphone\tis unavailable".into(),
        }));
    pump(cx);
    assert_eq!(
        mode(&probe, cx),
        OverlayMode::Error {
            message: "the microphone is unavailable".into()
        }
    );
    assert!(overlay_window(&probe, cx).is_some());
    advance(cx, Duration::from_millis(ERROR_MS + 100));
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    // The snapshot-only error path (for example a failure without an effects
    // callback) also shows the safe sentence and dismisses on the timer.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("permission denied".into()),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(
        mode(&probe, cx),
        OverlayMode::Error {
            message: "permission denied".into()
        }
    );
    assert!(overlay_window(&probe, cx).is_some());
    advance(cx, Duration::from_millis(ERROR_MS + 100));
    assert!(overlay_window(&probe, cx).is_none());
}

#[gpui_kit::gpui::test]
fn a_dismissed_error_card_does_not_reappear_on_later_error_snapshots(cx: &mut TestAppContext) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("the microphone is unavailable".into()),
        held_players: vec![HeldPlayer {
            identity: "Spotify".into(),
            mode: "paused".into(),
        }],
        ..Default::default()
    });
    pump(cx);
    assert_eq!(
        mode(&probe, cx),
        OverlayMode::Error {
            message: "the microphone is unavailable".into()
        }
    );
    assert!(overlay_window(&probe, cx).is_some());

    // The card dismisses on its timer while the core is still in Error.
    advance(cx, Duration::from_millis(ERROR_MS + 100));
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    // A later snapshot while still Error (the media ticket released a held
    // player) changes a visible field but is not a new failure: the dismissed
    // card must not come back.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("the microphone is unavailable".into()),
        held_players: Vec::new(),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    // A genuinely new failure sentence while still Error shows once more.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("permission denied".into()),
        held_players: Vec::new(),
        ..Default::default()
    });
    pump(cx);
    assert_eq!(
        mode(&probe, cx),
        OverlayMode::Error {
            message: "permission denied".into()
        }
    );
    assert!(overlay_window(&probe, cx).is_some());
}

#[gpui_kit::gpui::test]
fn a_new_take_replaces_a_finished_card_and_show_popup_off_suppresses_creation(
    cx: &mut TestAppContext,
) {
    let core = FakeCore::new();
    let probe = start_probe(
        cx,
        Launch { background: true },
        OverlayPolicy::WaylandLayerShell,
        core,
    );
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::NoSpeech));
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::NoSpeech);
    let finished = overlay_window(&probe, cx).expect("finished card is visible");

    // A new take replaces the finished card in the same overlay window.
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Listening);
    let active = overlay_window(&probe, cx).expect("the new take takes the overlay");
    assert_eq!(active.window_id(), finished.window_id());
    probe.core.set_phase(Phase::Idle);
    pump(cx);
    assert_eq!(mode(&probe, cx), OverlayMode::Hidden);
    assert!(overlay_window(&probe, cx).is_none());

    // show_popup=false suppresses the overlay for active, finished and error
    // states; turning it back on live lets the current state show; turning it
    // off again hides it.
    let off = Settings {
        show_popup: false,
        ..Settings::default()
    };
    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&off)));
    pump(cx);
    probe.core.set_phase(Phase::Recording);
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
    assert!(probe.host.read_with(cx, |host, _| {
        host.overlay_status_label().contains("show popup off")
    }));
    probe
        .core
        .push_update(CoreUpdate::Outcome(FinishOutcome::Error {
            message: "the microphone is unavailable".into(),
        }));
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
    assert!(matches!(mode(&probe, cx), OverlayMode::Error { .. }));

    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(
            &Settings::default(),
        )));
    pump(cx);
    assert!(overlay_window(&probe, cx).is_some());

    probe
        .core
        .push_update(CoreUpdate::SettingsUpdated(snapshot_of(&off)));
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
}
