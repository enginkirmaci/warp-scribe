//! Headless probes for the T21 production host shell: a retained app-level
//! host, the placeholder main window, the non-focusing layer-shell overlay,
//! tray event delivery, core snapshot/update pumping, close-to-tray and the
//! explicit quit path.
//!
//! The headless core (T19/T20) is represented by a small fake snapshot behind
//! `CoreBackend`; the real door/instance/integration is exercised by the live
//! owner-assisted check and the separate core/CLI probes. Focus, placement and
//! the SNI host remain real-desktop facts recorded in ADR 0005.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use warp_scribe::core_host::{CoreBackend, CoreCommand, CoreSnapshot, CoreUpdate, HostRequest};
use warp_scribe::host::{Host, HostConfig, HostEvent, Launch};
use warp_scribe::overlay::OverlayPolicy;
use warp_scribe::tray::TrayPhase;
use warp_scribe_core::session::Phase;

#[derive(Default)]
struct FakeState {
    snapshot: CoreSnapshot,
    updates: Vec<CoreUpdate>,
    commands: Vec<CoreCommand>,
    host_requests: Vec<HostRequest>,
    shutdowns: usize,
    endpoint_files: Option<(PathBuf, PathBuf)>,
}

/// A scriptable core behind `CoreBackend`. It records tray commands and
/// explicit shutdowns and can relay door requests exactly like the production
/// core does.
#[derive(Clone)]
struct FakeCore(Arc<Mutex<FakeState>>);

impl FakeCore {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(FakeState::default())))
    }

    fn with_endpoints(dir: &std::path::Path) -> Self {
        let port = dir.join("ipc.port");
        let token = dir.join("ipc.token");
        std::fs::write(&port, "45454\n").unwrap();
        std::fs::write(&token, "probe-token\n").unwrap();
        Self(Arc::new(Mutex::new(FakeState {
            endpoint_files: Some((port, token)),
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
        self.0.lock().unwrap().updates.push(update);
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

    // The real placeholder view renders: root and status card are in the frame.
    let mut view = VisualTestContext::from_window(main, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("scribe-main").is_some());
    assert!(view.debug_bounds("scribe-status-card").is_some());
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

    // Error hides the overlay and reports error through the tray/snapshot.
    probe.core.set_snapshot(CoreSnapshot {
        phase: Phase::Error,
        last_error: Some("the microphone is unavailable".into()),
        ..Default::default()
    });
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.tray_phase()),
        TrayPhase::Error
    );
    assert!(probe.host.read_with(cx, |host, _| {
        host.snapshot().detail().contains("microphone")
    }));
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
