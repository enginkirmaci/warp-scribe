//! Automated gate tests for the T06 guarded paste fallback seam.
//!
//! These tests never connect to the running compositor or inject keys. They
//! drive the pure tracker/guard seam with fake events, fake probes and a fake
//! injector. The opt-in live tests at the bottom are `#[ignore]` and are not
//! part of `cargo test`; see docs/adr/0004-paste-focus.md.

use warp_scribe_core::paste_fallback::{
    ActiveTarget, EVDEV_KEY_V, InjectionStep, KeyInjector, PasteChord, PasteError, PasteTarget,
    ToplevelEvent, ToplevelTracker, capture_target, chord_modifier_mask, chord_steps,
    guarded_paste, is_own_app_id, is_terminal_app_id, missing_protocols, state_has_activated,
    verify_active,
};

fn apply_toplevel(
    tracker: &mut ToplevelTracker,
    handle: u64,
    app_id: &str,
    title: &str,
    activated: bool,
) {
    tracker.apply(ToplevelEvent::Created { handle });
    tracker.apply(ToplevelEvent::AppId { handle, app_id });
    tracker.apply(ToplevelEvent::Title { handle, title });
    tracker.apply(ToplevelEvent::Activated { handle, activated });
    tracker.apply(ToplevelEvent::Done { handle });
}

fn set_title(tracker: &mut ToplevelTracker, handle: u64, title: &str) {
    tracker.apply(ToplevelEvent::Title { handle, title });
    tracker.apply(ToplevelEvent::Done { handle });
}

fn set_app_id(tracker: &mut ToplevelTracker, handle: u64, app_id: &str) {
    tracker.apply(ToplevelEvent::AppId { handle, app_id });
    tracker.apply(ToplevelEvent::Done { handle });
}

fn set_activated(tracker: &mut ToplevelTracker, handle: u64, activated: bool) {
    tracker.apply(ToplevelEvent::Activated { handle, activated });
    tracker.apply(ToplevelEvent::Done { handle });
}

fn close(tracker: &mut ToplevelTracker, handle: u64) {
    tracker.apply(ToplevelEvent::Closed { handle });
}

struct FakeProbe {
    active: ActiveTarget,
    calls: usize,
}

impl FakeProbe {
    fn new(active: ActiveTarget) -> Self {
        Self { active, calls: 0 }
    }
}

impl warp_scribe_core::paste_fallback::TargetProbe for FakeProbe {
    fn active_target(&mut self) -> Result<ActiveTarget, PasteError> {
        self.calls += 1;
        Ok(self.active.clone())
    }
}

#[derive(Default)]
struct FakeInjector {
    calls: Vec<PasteChord>,
    fail: Option<PasteError>,
}

impl FakeInjector {
    fn new() -> Self {
        Self::default()
    }

    fn failing(error: PasteError) -> Self {
        Self {
            calls: Vec::new(),
            fail: Some(error),
        }
    }
}

impl KeyInjector for FakeInjector {
    fn inject_chord(&mut self, chord: PasteChord) -> Result<(), PasteError> {
        self.calls.push(chord);
        match &self.fail {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
}

fn capture(tracker: &mut ToplevelTracker, handle: u64, app_id: &str, title: &str) -> PasteTarget {
    apply_toplevel(tracker, handle, app_id, title, true);
    capture_target(tracker).expect("capturable external target")
}

#[test]
fn pending_properties_are_committed_only_on_done() {
    let mut tracker = ToplevelTracker::new();
    tracker.apply(ToplevelEvent::Created { handle: 7 });
    tracker.apply(ToplevelEvent::AppId {
        handle: 7,
        app_id: "org.gnome.Nautilus",
    });
    tracker.apply(ToplevelEvent::Title {
        handle: 7,
        title: "Files",
    });
    tracker.apply(ToplevelEvent::Activated {
        handle: 7,
        activated: true,
    });
    assert_eq!(tracker.active_external(), ActiveTarget::None);
    tracker.apply(ToplevelEvent::Done { handle: 7 });
    match tracker.active_external() {
        ActiveTarget::External(target) => {
            assert_eq!(target.handle, 7);
            assert_eq!(target.app_id, "org.gnome.Nautilus");
            assert_eq!(target.title, "Files");
            assert!(!target.terminal);
        }
        other => panic!("expected external target, got {other:?}"),
    }
}

#[test]
fn no_active_window_cannot_be_captured() {
    let mut tracker = ToplevelTracker::new();
    apply_toplevel(&mut tracker, 1, "org.gnome.Nautilus", "Files", false);
    assert_eq!(tracker.active_external(), ActiveTarget::None);
    assert_eq!(
        capture_target(&mut tracker),
        Err(PasteError::NoActiveTarget)
    );
    let mut injector = FakeInjector::new();
    let target = PasteTarget {
        handle: 1,
        app_id: "org.gnome.Nautilus".to_owned(),
        title: "Files".to_owned(),
        terminal: false,
        focus_epoch: tracker.focus_epoch(),
    };
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::TargetChanged)
    );
    assert!(injector.calls.is_empty());
}

#[test]
fn own_window_is_never_a_target() {
    let mut tracker = ToplevelTracker::new();
    apply_toplevel(&mut tracker, 1, "warp-scribe", "Warp Scribe", true);
    assert_eq!(tracker.active_external(), ActiveTarget::OwnWindow);
    assert_eq!(
        capture_target(&mut tracker),
        Err(PasteError::OwnWindowActive)
    );
    let mut injector = FakeInjector::new();
    let target = PasteTarget {
        handle: 1,
        app_id: "warp-scribe".to_owned(),
        title: "Warp Scribe".to_owned(),
        terminal: false,
        focus_epoch: tracker.focus_epoch(),
    };
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::OwnWindowActive)
    );
    assert!(injector.calls.is_empty());

    // A title-only Warp Scribe window with no app id is also excluded.
    let mut tracker = ToplevelTracker::new();
    apply_toplevel(&mut tracker, 2, "", "Warp Scribe — History", true);
    assert_eq!(
        capture_target(&mut tracker),
        Err(PasteError::OwnWindowActive)
    );
}

#[test]
fn own_window_becoming_active_after_capture_prevents_injection() {
    let mut tracker = ToplevelTracker::new();
    let target = capture(&mut tracker, 1, "Alacritty", "shell");
    let mut injector = FakeInjector::new();
    // Focus moves from the terminal to Warp Scribe's own main window.
    set_activated(&mut tracker, 1, false);
    apply_toplevel(&mut tracker, 2, "warp-scribe", "Warp Scribe", true);
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::OwnWindowActive)
    );
    assert!(
        injector.calls.is_empty(),
        "no synthetic key events on own window"
    );
}

#[test]
fn focus_moved_between_capture_and_paste_prevents_injection() {
    let mut tracker = ToplevelTracker::new();
    let target = capture(&mut tracker, 1, "org.gnome.Nautilus", "Files");
    let mut injector = FakeInjector::new();
    // User alt-tabs to another external window while the take is running.
    set_activated(&mut tracker, 1, false);
    apply_toplevel(&mut tracker, 2, "code", "Visual Studio Code", true);
    match tracker.active_external() {
        ActiveTarget::External(current) => {
            assert_eq!(current.handle, 2);
            assert_ne!(current.focus_epoch, target.focus_epoch);
        }
        other => panic!("expected new external target, got {other:?}"),
    }
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::TargetChanged)
    );
    assert!(
        injector.calls.is_empty(),
        "focus move must send no synthetic keys"
    );
}

#[test]
fn focus_move_that_returns_to_the_same_window_still_prevents_injection() {
    let mut tracker = ToplevelTracker::new();
    let target = capture(&mut tracker, 1, "kitty", "shell");
    let mut injector = FakeInjector::new();
    set_activated(&mut tracker, 1, false);
    set_activated(&mut tracker, 1, true);
    match tracker.active_external() {
        ActiveTarget::External(current) => {
            assert_eq!(current.handle, 1);
            assert_ne!(
                current.focus_epoch, target.focus_epoch,
                "any activation change bumps the focus epoch"
            );
        }
        other => panic!("expected target, got {other:?}"),
    }
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::TargetChanged)
    );
    assert!(injector.calls.is_empty());
}

#[test]
fn title_change_is_allowed_but_app_id_change_is_not() {
    let mut tracker = ToplevelTracker::new();
    let target = capture(&mut tracker, 1, "org.gnome.Nautilus", "Files");
    let mut injector = FakeInjector::new();
    set_title(&mut tracker, 1, "Files — Home");
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Ok(warp_scribe_core::paste_fallback::PasteOutcome {
            target: target.clone(),
            chord: PasteChord::CtrlV,
        })
    );
    assert_eq!(injector.calls, vec![PasteChord::CtrlV]);

    // Re-capture after the title change, then a different app-id on the same
    // handle is still a different target.
    let target = capture(&mut tracker, 1, "org.gnome.Nautilus", "Files — Home");
    set_app_id(&mut tracker, 1, "firefox");
    let mut injector = FakeInjector::new();
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::TargetChanged)
    );
    assert!(injector.calls.is_empty());
}

#[test]
fn closing_the_target_prevents_injection() {
    let mut tracker = ToplevelTracker::new();
    let target = capture(&mut tracker, 1, "org.gnome.Nautilus", "Files");
    let mut injector = FakeInjector::new();
    close(&mut tracker, 1);
    assert_eq!(tracker.active_external(), ActiveTarget::None);
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::TargetChanged)
    );
    assert!(injector.calls.is_empty());
}

#[test]
fn ambiguous_activation_is_refused() {
    let mut tracker = ToplevelTracker::new();
    apply_toplevel(&mut tracker, 1, "org.gnome.Nautilus", "Files", true);
    apply_toplevel(&mut tracker, 2, "kitty", "shell", true);
    assert_eq!(tracker.active_external(), ActiveTarget::Ambiguous);
    assert_eq!(
        capture_target(&mut tracker),
        Err(PasteError::AmbiguousActiveWindow)
    );
    let mut injector = FakeInjector::new();
    let target = PasteTarget {
        handle: 1,
        app_id: "org.gnome.Nautilus".to_owned(),
        title: "Files".to_owned(),
        terminal: false,
        focus_epoch: tracker.focus_epoch(),
    };
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::AmbiguousActiveWindow)
    );
    assert!(injector.calls.is_empty());
}

#[test]
fn terminals_get_ctrl_shift_v_and_other_apps_get_ctrl_v() {
    for app_id in [
        "Alacritty",
        "kitty",
        "foot",
        "org.gnome.Terminal",
        "org.wezfurlong.wezterm",
    ] {
        assert!(is_terminal_app_id(app_id), "{app_id} should be a terminal");
        let mut tracker = ToplevelTracker::new();
        let target = capture(&mut tracker, 1, app_id, "shell");
        assert!(target.terminal);
        assert_eq!(target.chord(), PasteChord::CtrlShiftV);
        let mut injector = FakeInjector::new();
        let outcome = guarded_paste(&mut tracker, &mut injector, &target).expect("paste allowed");
        assert_eq!(outcome.chord, PasteChord::CtrlShiftV);
        assert_eq!(injector.calls, vec![PasteChord::CtrlShiftV]);
    }
    for app_id in ["org.gnome.Nautilus", "code", "chromium", "firefox"] {
        assert!(!is_terminal_app_id(app_id), "{app_id} is not a terminal");
        let mut tracker = ToplevelTracker::new();
        let target = capture(&mut tracker, 1, app_id, "window");
        assert!(!target.terminal);
        assert_eq!(target.chord(), PasteChord::CtrlV);
        let mut injector = FakeInjector::new();
        let outcome = guarded_paste(&mut tracker, &mut injector, &target).expect("paste allowed");
        assert_eq!(outcome.chord, PasteChord::CtrlV);
        assert_eq!(injector.calls, vec![PasteChord::CtrlV]);
    }
    assert!(is_own_app_id("warp-scribe"));
    assert!(is_own_app_id("Warp-Scribe-Overlay"));
    assert!(!is_own_app_id("kitty"));
}

#[test]
fn injector_failure_is_reported_and_not_retried() {
    let mut tracker = ToplevelTracker::new();
    let target = capture(&mut tracker, 1, "org.gnome.Nautilus", "Files");
    let mut injector = FakeInjector::failing(PasteError::InjectionFailed("boom".to_owned()));
    assert_eq!(
        guarded_paste(&mut tracker, &mut injector, &target),
        Err(PasteError::InjectionFailed("boom".to_owned()))
    );
    assert_eq!(injector.calls.len(), 1, "exactly one injection attempt");
}

#[test]
fn fake_probe_is_checked_before_the_injector() {
    let target = PasteTarget {
        handle: 11,
        app_id: "kitty".to_owned(),
        title: "shell".to_owned(),
        terminal: true,
        focus_epoch: 4,
    };
    let mut probe = FakeProbe::new(ActiveTarget::External(target.clone()));
    let mut injector = FakeInjector::new();
    let outcome = guarded_paste(&mut probe, &mut injector, &target).expect("same target");
    assert_eq!(probe.calls, 1);
    assert_eq!(injector.calls, vec![PasteChord::CtrlShiftV]);
    assert_eq!(outcome.chord, PasteChord::CtrlShiftV);

    // The probe now reports a different active toplevel; injector is not called.
    let mut probe = FakeProbe::new(ActiveTarget::None);
    let mut injector = FakeInjector::new();
    assert_eq!(
        guarded_paste(&mut probe, &mut injector, &target),
        Err(PasteError::TargetChanged)
    );
    assert_eq!(probe.calls, 1);
    assert!(injector.calls.is_empty());

    // Own window active at paste time.
    let mut probe = FakeProbe::new(ActiveTarget::OwnWindow);
    let mut injector = FakeInjector::new();
    assert_eq!(
        guarded_paste(&mut probe, &mut injector, &target),
        Err(PasteError::OwnWindowActive)
    );
    assert!(injector.calls.is_empty());

    // verify_active is the shared check used by both the pure seam and the
    // Wayland backend.
    assert_eq!(
        verify_active(&target, &ActiveTarget::External(target.clone())),
        Ok(())
    );
    let mut other = target.clone();
    other.handle = 12;
    assert_eq!(
        verify_active(&target, &ActiveTarget::External(other)),
        Err(PasteError::TargetChanged)
    );
}

#[test]
fn chord_plan_is_exactly_one_paste_and_releases_modifiers() {
    let ctrl_mask = 1 << 2; // Control is mod index 2 in a standard us keymap
    let shift_mask = 1 << 0; // Shift is mod index 0
    let ctrl_v = chord_steps(PasteChord::CtrlV, ctrl_mask, shift_mask);
    assert_eq!(
        ctrl_v,
        [
            InjectionStep::Modifiers {
                depressed: ctrl_mask
            },
            InjectionStep::Key {
                keycode: EVDEV_KEY_V,
                pressed: true
            },
            InjectionStep::Key {
                keycode: EVDEV_KEY_V,
                pressed: false
            },
            InjectionStep::Modifiers { depressed: 0 },
        ]
    );
    let ctrl_shift_v = chord_steps(PasteChord::CtrlShiftV, ctrl_mask, shift_mask);
    assert_eq!(
        ctrl_shift_v,
        [
            InjectionStep::Modifiers {
                depressed: ctrl_mask | shift_mask
            },
            InjectionStep::Key {
                keycode: EVDEV_KEY_V,
                pressed: true
            },
            InjectionStep::Key {
                keycode: EVDEV_KEY_V,
                pressed: false
            },
            InjectionStep::Modifiers { depressed: 0 },
        ]
    );
    for plan in [ctrl_v, ctrl_shift_v] {
        let presses = plan
            .iter()
            .filter(|step| matches!(step, InjectionStep::Key { pressed: true, .. }))
            .count();
        let releases = plan
            .iter()
            .filter(|step| matches!(step, InjectionStep::Key { pressed: false, .. }))
            .count();
        assert_eq!(presses, 1, "exactly one key press");
        assert_eq!(releases, 1, "exactly one key release");
        assert!(plan.iter().all(|step| match step {
            InjectionStep::Key { keycode, .. } => *keycode == EVDEV_KEY_V,
            InjectionStep::Modifiers { .. } => true,
        }));
        match plan.last() {
            Some(InjectionStep::Modifiers { depressed: 0 }) => {}
            other => panic!("chord must release modifiers at the end, got {other:?}"),
        }
    }
    assert_eq!(
        chord_modifier_mask(PasteChord::CtrlV, ctrl_mask, shift_mask),
        ctrl_mask
    );
    assert_eq!(
        chord_modifier_mask(PasteChord::CtrlShiftV, ctrl_mask, shift_mask),
        ctrl_mask | shift_mask
    );
}

#[test]
fn missing_protocols_are_reported_by_name() {
    let all = [
        "wl_seat",
        "zwlr_foreign_toplevel_manager_v1",
        "zwp_virtual_keyboard_manager_v1",
    ];
    assert!(missing_protocols(all).is_empty());
    assert_eq!(
        missing_protocols(["wl_seat", "zwlr_foreign_toplevel_manager_v1"]),
        vec!["zwp_virtual_keyboard_manager_v1"]
    );
    assert_eq!(
        missing_protocols(["wl_seat"]),
        vec![
            "zwlr_foreign_toplevel_manager_v1",
            "zwp_virtual_keyboard_manager_v1"
        ]
    );
    assert_eq!(
        missing_protocols(Vec::<&str>::new()),
        vec![
            "wl_seat",
            "zwlr_foreign_toplevel_manager_v1",
            "zwp_virtual_keyboard_manager_v1"
        ]
    );
    assert_eq!(
        missing_protocols(["wl_seat", "wl_compositor", "xdg_wm_base"]),
        vec![
            "zwlr_foreign_toplevel_manager_v1",
            "zwp_virtual_keyboard_manager_v1"
        ]
    );
    assert_eq!(
        PasteError::ProtocolUnavailable("wl_seat").to_string(),
        "required Wayland protocol is missing: wl_seat"
    );
}

#[test]
fn toplevel_state_bytes_decode_activated() {
    assert!(!state_has_activated(&[]));
    assert!(!state_has_activated(&0u32.to_ne_bytes()));
    assert!(!state_has_activated(&1u32.to_ne_bytes()));
    assert!(state_has_activated(&2u32.to_ne_bytes()));
    let mut states = Vec::new();
    states.extend_from_slice(&0u32.to_ne_bytes());
    states.extend_from_slice(&2u32.to_ne_bytes());
    assert!(state_has_activated(&states));
    // Trailing/invalid bytes are ignored rather than panicking.
    assert!(!state_has_activated(&[2, 0, 0]));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "owner-assisted live protocol discovery; connects read-only to the running compositor"]
fn live_protocol_discovery() {
    use warp_scribe_core::paste_fallback::{REQUIRED_PROTOCOLS, discover_wayland_protocols};
    let globals = discover_wayland_protocols().expect("Wayland connection");
    for (name, version) in &globals {
        println!("{name} v{version}");
    }
    for required in REQUIRED_PROTOCOLS {
        assert!(
            globals.iter().any(|(name, _)| name == required),
            "missing required global {required}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "owner-assisted live paste gate: connects to the compositor and injects once; set WARP_SCRIBE_LIVE_PASTE=1"]
fn live_guarded_paste_smoke() {
    use std::time::Duration;
    use warp_scribe_core::paste_fallback::WaylandPaste;
    if std::env::var_os("WARP_SCRIBE_LIVE_PASTE").is_none() {
        eprintln!("not run: set WARP_SCRIBE_LIVE_PASTE=1 to opt in");
        return;
    }
    let capture_delay: u64 = std::env::var("WARP_SCRIBE_LIVE_PASTE_CAPTURE_DELAY")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let paste_delay: u64 = std::env::var("WARP_SCRIBE_LIVE_PASTE_DELAY")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    let mut paste = WaylandPaste::connect().expect("Wayland connection and protocols");
    eprintln!(
        "Focus the target window; capturing the active external toplevel in {capture_delay}s..."
    );
    std::thread::sleep(Duration::from_secs(capture_delay));
    let target = match paste.capture_target() {
        Ok(target) => target,
        Err(error) => {
            eprintln!("capture refused (no injection happened): {error}");
            return;
        }
    };
    eprintln!(
        "Captured app_id={} terminal={} chord={:?}; injecting in {paste_delay}s. \
         Switch focus now to test the focus-move refusal.",
        target.app_id,
        target.terminal,
        target.chord()
    );
    std::thread::sleep(Duration::from_secs(paste_delay));
    match paste.paste_if_unchanged(&target) {
        Ok(outcome) => eprintln!(
            "INJECTED exactly once: chord={:?} app_id={}",
            outcome.chord, outcome.target.app_id
        ),
        Err(error) => eprintln!("REFUSED (no synthetic key sent): {error}"),
    }
}
