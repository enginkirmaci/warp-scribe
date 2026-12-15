//! Headless probes for the T07 surface host: the normal main window, the
//! non-focusing layer-shell overlay window, close-to-tray under
//! `QuitMode::Explicit`, the second-launch door forward, tray event delivery
//! and the explicit quit path.
//!
//! These exercise the real views and the real host entity through the
//! `warp_scribe` library boundary. Focus, placement and the SNI host itself
//! are real-desktop facts and are recorded in `docs/adr/0005-gpui-surfaces.md`;
//! nothing here claims to prove them headlessly.

use std::sync::mpsc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use warp_scribe::door::{self, cmd};
use warp_scribe::host::{AppEvent, Host, HostConfig, Launch};
use warp_scribe::overlay::OverlayPolicy;
use warp_scribe::tray::Phase;

struct Probe {
    host: Entity<Host>,
    events: mpsc::Sender<AppEvent>,
    dir: tempfile::TempDir,
}

fn start_probe(
    cx: &mut TestAppContext,
    launch: Launch,
    policy: OverlayPolicy,
    start_tray: bool,
) -> Probe {
    cx.update(gpui_kit::init);
    cx.update(warp_scribe::theme::apply_kit_theme);
    let dir = tempfile::tempdir().expect("a scratch data folder");
    let data_dir = dir.path().to_path_buf();
    let (events_tx, events_rx) = mpsc::channel();
    let host = cx.update(|cx| {
        cx.new(|cx| {
            Host::new(
                HostConfig {
                    data_dir,
                    launch,
                    overlay_policy: policy,
                    events_tx: events_tx.clone(),
                    events_rx,
                    start_tray,
                },
                cx,
            )
        })
    });
    host.update(cx, |host, cx| host.start(cx));
    Probe {
        host,
        events: events_tx,
        dir,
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
fn a_normal_launch_opens_main_and_closing_it_keeps_the_host_and_door_alive(
    cx: &mut TestAppContext,
) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        false,
    );
    cx.run_until_parked();

    let main = main_window(&probe, cx).expect("a normal launch opens the main window");
    assert!(probe.dir.path().join("ipc.port").exists());
    assert!(probe.dir.path().join("ipc.token").exists());
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.door_port().is_some())
    );

    // The real view renders: the probe's root and status card are in the frame.
    let mut view = VisualTestContext::from_window(main, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(view.debug_bounds("probe-main").is_some());
    assert!(view.debug_bounds("probe-status-card").is_some());
    drop(view);

    // Closing the main window removes the window, not the process or the door.
    probe.host.update(cx, |host, cx| host.close_main(cx));
    cx.run_until_parked();
    pump(cx);
    assert!(main_window(&probe, cx).is_none());
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert!(
        probe.dir.path().join("ipc.port").exists(),
        "the door outlives the last window"
    );
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.door_port().is_some())
    );
}

#[gpui_kit::gpui::test]
fn a_second_launch_forwards_open_and_a_background_ping_does_not_open_a_window(
    cx: &mut TestAppContext,
) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        false,
    );
    cx.run_until_parked();
    assert!(main_window(&probe, cx).is_some());

    probe.host.update(cx, |host, cx| host.close_main(cx));
    cx.run_until_parked();
    pump(cx);
    assert!(main_window(&probe, cx).is_none());

    // A repeated autostart launch pings only: the live instance stays closed
    // and the second process has nothing to open.
    assert!(door::forward(probe.dir.path(), cmd::PING));
    pump(cx);
    assert!(
        main_window(&probe, cx).is_none(),
        "a background liveness probe opens nothing"
    );

    // A normal second launch forwards "open": the live host reopens the main
    // window; no second host is constructed by the client path.
    assert!(door::forward(probe.dir.path(), cmd::OPEN));
    pump(cx);
    assert!(
        main_window(&probe, cx).is_some(),
        "the forwarded open reopens the main window"
    );
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.forwarded_opens()),
        1
    );
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
}

#[gpui_kit::gpui::test]
fn the_overlay_opens_as_its_own_window_and_hides_without_touching_main(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        false,
    );
    cx.run_until_parked();
    let main = main_window(&probe, cx).expect("main window");

    probe.host.update(cx, |host, cx| host.show_overlay(cx));
    cx.run_until_parked();
    let overlay = overlay_window(&probe, cx).expect("the overlay window opens");
    assert_ne!(overlay.window_id(), main.window_id());
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_error().is_none())
    );

    let mut view = VisualTestContext::from_window(overlay, cx);
    view.run_until_parked();
    view.update(|window, cx| drop(window.draw(cx)));
    assert!(
        view.debug_bounds("probe-overlay").is_some(),
        "the real overlay view draws in its layer-shell window"
    );
    drop(view);

    // One overlay per take: a second show request keeps the existing window.
    probe.host.update(cx, |host, cx| host.show_overlay(cx));
    assert_eq!(overlay_window(&probe, cx), Some(overlay));
    assert_eq!(main_window(&probe, cx), Some(main));

    // Hiding removes the overlay only; the main window and host continue.
    probe.host.update(cx, |host, cx| host.hide_overlay(cx));
    cx.run_until_parked();
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
    assert_eq!(main_window(&probe, cx), Some(main));
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.overlay_status_label().contains("hidden"))
    );
}

#[gpui_kit::gpui::test]
fn a_disabled_overlay_policy_creates_no_window_and_records_the_reason(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::Disabled("no layer-shell on this compositor".into()),
        false,
    );
    cx.run_until_parked();
    let windows_before = cx.update(|cx| cx.windows().len());

    probe.host.update(cx, |host, cx| host.show_overlay(cx));
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        windows_before,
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
fn background_launch_opens_no_window_until_a_request_comes(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch {
            background: true,
            probe_overlay_ms: None,
        },
        OverlayPolicy::WaylandLayerShell,
        false,
    );
    cx.run_until_parked();
    assert!(main_window(&probe, cx).is_none());
    assert_eq!(cx.update(|cx| cx.windows().len()), 0);

    probe
        .events
        .send(AppEvent::Open)
        .expect("the host is alive");
    pump(cx);
    assert!(main_window(&probe, cx).is_some());
}

#[gpui_kit::gpui::test]
fn the_host_is_retained_for_the_app_lifetime_without_any_window_handle(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(warp_scribe::theme::apply_kit_theme);
    let dir = tempfile::tempdir().expect("a scratch data folder");
    let (events_tx, events_rx) = mpsc::channel();
    let host = cx.update(|cx| {
        cx.new(|cx| {
            Host::new(
                HostConfig {
                    data_dir: dir.path().to_path_buf(),
                    launch: Launch {
                        background: true,
                        probe_overlay_ms: None,
                    },
                    overlay_policy: OverlayPolicy::WaylandLayerShell,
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
    // retention keeps the background host alive for the tray and the door.
    drop(host);

    events_tx
        .send(AppEvent::Open)
        .expect("the host is retained");
    pump(cx);
    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        1,
        "the retained host still drains events and opens the main window"
    );

    // A second launch's door forward reaches the retained host too.
    assert!(door::forward(dir.path(), cmd::OPEN));
    pump(cx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
}

#[gpui_kit::gpui::test]
fn the_probe_overlay_hook_shows_and_hides_on_its_timer(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch {
            background: true,
            probe_overlay_ms: Some(200),
        },
        OverlayPolicy::WaylandLayerShell,
        false,
    );

    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
    assert!(
        overlay_window(&probe, cx).is_some(),
        "the overlay shows after the startup delay"
    );

    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    assert!(
        overlay_window(&probe, cx).is_none(),
        "the overlay hides after its duration"
    );
    assert!(!probe.host.read_with(cx, |host, _| host.is_quitting()));
}

#[gpui_kit::gpui::test]
fn tray_events_are_pumped_and_explicit_quit_stops_the_door(cx: &mut TestAppContext) {
    let probe = start_probe(
        cx,
        Launch::default(),
        OverlayPolicy::WaylandLayerShell,
        false,
    );
    cx.run_until_parked();
    let main = main_window(&probe, cx).expect("main window");

    probe
        .events
        .send(AppEvent::ShowOverlay)
        .expect("event receiver lives");
    pump(cx);
    assert!(overlay_window(&probe, cx).is_some());

    probe
        .events
        .send(AppEvent::CyclePhase)
        .expect("event receiver lives");
    pump(cx);
    assert_eq!(
        probe.host.read_with(cx, |host, _| host.phase()),
        Phase::Listening
    );

    probe
        .events
        .send(AppEvent::HideOverlay)
        .expect("event receiver lives");
    pump(cx);
    assert!(overlay_window(&probe, cx).is_none());
    assert!(probe.dir.path().join("ipc.port").exists());

    probe
        .events
        .send(AppEvent::Quit)
        .expect("event receiver lives");
    pump(cx);

    assert!(probe.host.read_with(cx, |host, _| host.is_quitting()));
    assert!(
        probe
            .host
            .read_with(cx, |host, _| host.door_port().is_none())
    );
    assert!(
        !probe.dir.path().join("ipc.port").exists(),
        "explicit quit retires the door endpoint"
    );
    assert!(!probe.dir.path().join("ipc.token").exists());
    // Quit did not depend on closing the main window first.
    assert_eq!(main_window(&probe, cx), Some(main));
}
