//! The production app-level host: one retained entity owns the windows, the
//! overlay, the tray link and the last core snapshot.
//!
//! The headless core (controller, session, door and instance lock) lives in
//! `warp-scribe-core` (T19) behind [`CoreBackend`]; this entity never
//! constructs a session. It reads the cached snapshot, forwards tray/window
//! commands to the core and applies the resulting state to the tray, the
//! overlay and the placeholder main window on a timer pump.
//!
//! Hard rules from the T07 gate, kept here:
//!
//! - **The main window is just a view.** Closing it removes the window and
//!   clears the handle; it never asks the application to quit. Under
//!   `QuitMode::Explicit`, only [`Host::quit`] (tray Quit, the CLI's relayed
//!   `quit`, or an explicit host request) ends the process.
//! - **Retain the host app-wide.** `--background` has no window holding a
//!   strong handle, and every task/observer here is weak, so a GPUI global
//!   ([`HostRetainer`]) keeps the entity alive for the app lifetime.
//! - **Open windows outside `host.update`.** `gpui_kit::open_window` draws the
//!   new view synchronously and the views read the host, so window creation
//!   is scheduled with `cx.defer` and runs after the entity lease ends.
//! - **Window-closed callbacks only post events.** GPUI fires
//!   `on_window_closed` inside `update_window`; posting a [`HostEvent`] and
//!   draining it on the pump avoids re-entering the host entity.
//! - **Poll, do not rely on foreground wakeups.** This GPUI does not service
//!   cross-thread channel wakeups on foreground tasks, so the pump polls on a
//!   background-executor timer.

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, TitlebarOptions, WindowBounds,
    WindowId, WindowOptions, px, size,
};

use crate::core_host::{CoreBackend, CoreCommand, CoreSnapshot, CoreUpdate, HostRequest};
use crate::overlay::{self, OverlayPolicy, OverlayView};
use crate::tray::{TrayLink, TrayPhase, TrayState};
use crate::ui::window::MainWindow;

/// How often the foreground pump drains cross-thread events and polls the
/// core snapshot.
const POLL_INTERVAL: Duration = Duration::from_millis(40);

/// The launch contract: `warp-scribe [--background] [--version|-V]`. Unknown
/// arguments are ignored so a stale desktop shortcut never blocks the window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// Start the core and tray without opening the main window (autostart's
    /// flag).
    pub background: bool,
}

impl Launch {
    /// Parse the arguments after argv[0]. `--version`/`-V` is answered before
    /// this runs, in `main`.
    pub fn parse<I>(args: I) -> Self
    where
        I: IntoIterator<Item = std::ffi::OsString>,
    {
        let mut launch = Self::default();
        for arg in args {
            if arg == "--background" {
                launch.background = true;
            }
        }
        launch
    }
}

/// Events from the tray thread and GPUI's window-closed callback. All are
/// drained on the GPUI thread by the pump.
#[derive(Clone, Debug)]
pub enum HostEvent {
    /// Open (or raise) the main window: tray left click / menu row.
    Open,
    Start,
    Stop,
    Toggle,
    /// Explicit quit: the only path that ends the process.
    Quit,
    /// A window closed; the host clears its handle but keeps running.
    WindowClosed(WindowId),
    TrayReady,
    TrayFailed(String),
}

/// The tray's state as the host reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayStatus {
    /// Not started in this host (the headless probes disable the tray).
    Off,
    /// Spawned; waiting for the tray thread's D-Bus answer.
    Starting,
    /// Registered with the StatusNotifier host.
    Ready,
    /// No SNI host / D-Bus / thread; the app keeps running without a tray.
    Unavailable(String),
}

impl TrayStatus {
    pub fn label(&self) -> String {
        match self {
            TrayStatus::Off => "off".into(),
            TrayStatus::Starting => "starting".into(),
            TrayStatus::Ready => "registered".into(),
            TrayStatus::Unavailable(reason) => format!("unavailable: {reason}"),
        }
    }
}

/// Everything `Host` needs to start, injected from `main` so the probes can
/// use a fake core snapshot and turn the tray off.
pub struct HostConfig {
    pub launch: Launch,
    pub overlay_policy: OverlayPolicy,
    pub core: Box<dyn CoreBackend>,
    pub events_tx: Sender<HostEvent>,
    pub events_rx: Receiver<HostEvent>,
    /// Start the real ksni tray. Headless probes pass `false`.
    pub start_tray: bool,
}

/// Keeps the host entity alive for the application's lifetime. Every task and
/// observer holds only a weak handle, and a background launch has no window
/// holding a strong one: without this, GPUI would release the host as soon as
/// `main`'s local handle leaves the run closure and the event pump would stop.
struct HostRetainer {
    // Held only to keep the entity alive for the app lifetime.
    _host: Entity<Host>,
}

impl gpui::Global for HostRetainer {}

/// The app-level host entity.
pub struct Host {
    launch: Launch,
    overlay_policy: OverlayPolicy,
    overlay_error: Option<String>,
    core: Box<dyn CoreBackend>,
    tray: Option<TrayLink>,
    tray_status: TrayStatus,
    events_tx: Sender<HostEvent>,
    events_rx: Receiver<HostEvent>,
    main_window: Option<AnyWindowHandle>,
    overlay_window: Option<AnyWindowHandle>,
    main_open_scheduled: bool,
    overlay_open_scheduled: bool,
    /// Headless-probe seam: behaves as if clearing the overlay's input region
    /// failed, so the probe can assert the window is removed and the overlay
    /// is recorded unavailable. Production never sets this.
    overlay_input_region_failure: bool,
    snapshot: CoreSnapshot,
    partial: Option<String>,
    level: Vec<f32>,
    quitting: bool,
}

impl Host {
    /// Build the host around a core backend: start the tray thread unless
    /// disabled. No window opens here; `start` runs once the entity exists.
    pub fn new(config: HostConfig, _cx: &mut Context<Self>) -> Self {
        let HostConfig {
            launch,
            overlay_policy,
            core,
            events_tx,
            events_rx,
            start_tray,
        } = config;

        let (tray, tray_status) = if start_tray {
            (
                Some(TrayLink::spawn(events_tx.clone())),
                TrayStatus::Starting,
            )
        } else {
            (None, TrayStatus::Off)
        };

        Self {
            launch,
            overlay_policy,
            overlay_error: None,
            core,
            tray,
            tray_status,
            events_tx,
            events_rx,
            main_window: None,
            overlay_window: None,
            main_open_scheduled: false,
            overlay_open_scheduled: false,
            overlay_input_region_failure: false,
            snapshot: CoreSnapshot::default(),
            partial: None,
            level: Vec::new(),
            quitting: false,
        }
    }

    /// Register the window-closed observer, start the foreground pump, apply
    /// the core's initial snapshot, and open the main window unless
    /// `--background`.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        // Retain the host for the app lifetime (see HostRetainer): the tray
        // and the core must still reach it after `--background` with no window.
        let retained = cx.entity();
        cx.set_global(HostRetainer { _host: retained });

        // Window closes are posted as events so a close triggered from inside
        // a host update can never re-enter the host entity.
        let events = self.events_tx.clone();
        cx.on_window_closed(move |_cx, window_id| {
            let _ = events.send(HostEvent::WindowClosed(window_id));
        })
        .detach();

        // Foreground pump: drain tray/window events, take door-relayed host
        // requests and poll the core snapshot on the GPUI thread.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let running = match this.update(cx, |host, cx| host.pump(cx)) {
                    Ok(running) => running,
                    Err(_) => break,
                };
                if !running {
                    break;
                }
            }
        })
        .detach();

        if !self.launch.background {
            self.open_or_raise_main(cx);
        } else {
            tracing::info!("started in the background: tray and core only, no main window");
        }

        let snapshot = self.core.snapshot();
        self.apply_snapshot(snapshot, cx);
    }

    /// Drain queued host events, core requests, live updates and the latest
    /// core snapshot. Returns `false` once the host is quitting so the pump
    /// stops.
    pub fn pump(&mut self, cx: &mut Context<Self>) -> bool {
        if self.quitting {
            return false;
        }
        let mut changed = false;
        while let Ok(event) = self.events_rx.try_recv() {
            if !self.handle_event(event, cx) {
                return false;
            }
            changed = true;
        }

        for request in self.core.take_host_requests() {
            match request {
                HostRequest::Open => {
                    tracing::info!("open request relayed by the core door");
                    self.open_or_raise_main(cx);
                    changed = true;
                }
                HostRequest::Quit => {
                    tracing::info!("quit request relayed by the core door");
                    self.quit(cx);
                    return false;
                }
            }
        }

        for update in self.core.take_updates() {
            match update {
                CoreUpdate::Partial(text) => {
                    self.partial = text.filter(|text| !text.trim().is_empty());
                    changed = true;
                }
                CoreUpdate::Level(level) => {
                    self.level = level;
                    changed = true;
                }
            }
        }

        let snapshot = self.core.snapshot();
        if self.snapshot.visible_change(&snapshot) {
            self.apply_snapshot(snapshot, cx);
            changed = true;
        } else if snapshot != self.snapshot {
            // Only elapsed time moved: keep the snapshot fresh without
            // repainting or pushing the same tray state again.
            self.snapshot = snapshot;
        }
        if changed {
            cx.notify();
        }
        !self.quitting
    }

    fn handle_event(&mut self, event: HostEvent, cx: &mut Context<Self>) -> bool {
        match event {
            HostEvent::Open => {
                self.open_or_raise_main(cx);
                true
            }
            HostEvent::Start => {
                tracing::info!("tray requested start");
                self.core.command(CoreCommand::Start);
                true
            }
            HostEvent::Stop => {
                tracing::info!("tray requested stop");
                self.core.command(CoreCommand::Stop);
                true
            }
            HostEvent::Toggle => {
                tracing::info!("tray requested toggle");
                self.core.command(CoreCommand::Toggle);
                true
            }
            HostEvent::Quit => {
                self.quit(cx);
                false
            }
            HostEvent::WindowClosed(window_id) => {
                self.window_closed(window_id, cx);
                true
            }
            HostEvent::TrayReady => {
                self.tray_status = TrayStatus::Ready;
                tracing::info!("tray registered with the StatusNotifier host");
                true
            }
            HostEvent::TrayFailed(reason) => {
                tracing::warn!("tray unavailable: {reason}");
                self.tray_status = TrayStatus::Unavailable(reason);
                true
            }
        }
    }

    fn apply_snapshot(&mut self, snapshot: CoreSnapshot, cx: &mut Context<Self>) {
        let phase_changed = self.snapshot.phase != snapshot.phase;
        let active = snapshot.is_active();
        let snapshot_partial = snapshot.partial.clone();
        self.snapshot = snapshot;
        if phase_changed {
            // Phase words only: never a transcript or a key.
            tracing::info!("core phase: {}", self.snapshot.phase);
        }
        if !active {
            self.partial = None;
            self.level.clear();
        } else if let Some(partial) = snapshot_partial {
            self.partial = Some(partial);
        }

        self.push_tray_state();
        if active {
            if self.overlay_window.is_none() && !self.overlay_open_scheduled {
                self.show_overlay(cx);
            }
        } else {
            self.hide_overlay(cx);
        }
        cx.notify();
    }

    fn push_tray_state(&self) {
        if let Some(tray) = &self.tray {
            tray.set_state(TrayState::from_snapshot(&self.snapshot));
        }
    }

    /// Open the main window, or raise the existing one.
    pub fn open_or_raise_main(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        if let Some(window) = self.main_window {
            match window.update(cx, |_, window, _| window.activate_window()) {
                Ok(()) => {
                    tracing::info!("main window raised by request");
                    return;
                }
                Err(_) => self.main_window = None,
            }
        }
        if self.main_open_scheduled {
            return;
        }
        self.main_open_scheduled = true;
        let host = cx.entity().downgrade();
        // `gpui_kit::open_window` draws the new view synchronously, and the
        // view reads the host: opening from inside `host.update` would
        // double-lease the host. A deferred effect runs after the entity
        // lease is released but before the update returns.
        cx.defer(move |cx| {
            let Some(host) = host.upgrade() else {
                return;
            };
            // The request may have gone stale while it sat in the effect
            // queue: a quit or another open must not be overtaken by a late
            // window creation. Re-check before opening and again before
            // assigning the handle.
            let (quitting, already_open) =
                host.read_with(&*cx, |host, _| (host.quitting, host.main_window.is_some()));
            if quitting || already_open {
                host.update(cx, |host, cx| {
                    host.main_open_scheduled = false;
                    if !host.quitting {
                        tracing::info!("discarding a stale main-window open request");
                    }
                    cx.notify();
                });
                return;
            }
            let opened = open_main_window(&host, cx);
            host.update(cx, |host, cx| {
                host.main_open_scheduled = false;
                match opened {
                    Ok(window) => {
                        if host.quitting || host.main_window.is_some() {
                            // The host quit (or another request won) while the
                            // window was being built: remove it instead of
                            // leaving a window behind after quit.
                            let _ = window.update(cx, |_, window, _| window.remove_window());
                            tracing::info!("discarding a stale main-window open request");
                        } else {
                            host.main_window = Some(window);
                            tracing::info!("main window opened");
                        }
                    }
                    Err(error) => {
                        tracing::error!("could not open the main window: {error}");
                    }
                }
                cx.notify();
            });
        });
    }

    /// Create the overlay window, respecting the session's policy. A failed
    /// layer-shell creation is recorded and surfaced; no focusable window is
    /// substituted.
    pub fn show_overlay(&mut self, cx: &mut Context<Self>) {
        if self.quitting
            || !self.snapshot.is_active()
            || self.overlay_window.is_some()
            || self.overlay_open_scheduled
        {
            return;
        }
        if let Some(reason) = self.overlay_policy.reason() {
            self.overlay_error = Some(reason.to_string());
            tracing::warn!("overlay unavailable: {reason}");
            cx.notify();
            return;
        }
        if overlay::overlay_window_options().is_none() {
            self.overlay_error = Some("layer-shell window kind unavailable".into());
            cx.notify();
            return;
        }
        self.overlay_open_scheduled = true;
        let host = cx.entity().downgrade();
        // Same reason as the main window: opening renders the new view
        // synchronously, so it must happen outside this host lease.
        cx.defer(move |cx| {
            let Some(host) = host.upgrade() else {
                return;
            };
            // A phase change or quit while this request sat in the effect
            // queue makes it stale: never map an overlay for an idle host.
            let (quitting, active, already_open, fail_input_region) = host.read_with(
                &*cx,
                |host, _| {
                    (
                        host.quitting,
                        host.snapshot.is_active(),
                        host.overlay_window.is_some(),
                        host.overlay_input_region_failure,
                    )
                },
            );
            if quitting || !active || already_open {
                host.update(cx, |host, cx| {
                    host.overlay_open_scheduled = false;
                    if !host.quitting && host.snapshot.is_active() {
                        tracing::info!("discarding a stale overlay open request");
                    }
                    cx.notify();
                });
                return;
            }
            let opened = open_overlay_window(&host, cx, fail_input_region);
            host.update(cx, |host, cx| {
                host.overlay_open_scheduled = false;
                match opened {
                    Ok(window) => {
                        if host.quitting
                            || !host.snapshot.is_active()
                            || host.overlay_window.is_some()
                        {
                            // Stale by the time the window was built: remove
                            // it so a quit/phase change cannot leave a mapped
                            // layer behind.
                            let _ = window.update(cx, |_, window, _| window.remove_window());
                            tracing::info!("discarding a stale overlay open request");
                        } else {
                            host.overlay_window = Some(window);
                            host.overlay_error = None;
                            tracing::info!(
                                "overlay shown: layer-shell namespace {} (focus false, keyboard interactivity none)",
                                overlay::OVERLAY_NAMESPACE
                            );
                        }
                    }
                    Err(error) => {
                        host.overlay_error = Some(error.to_string());
                        tracing::warn!("overlay unavailable: {error}");
                    }
                }
                cx.notify();
            });
        });
    }

    /// Remove the overlay window. Layer-shell options are creation-time in
    /// this GPUI, so the next take opens a fresh window.
    pub fn hide_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.overlay_window.take() else {
            return;
        };
        if window
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
        {
            tracing::info!("overlay hidden (window removed)");
        }
        cx.notify();
    }

    /// Close the main window while keeping the process, tray and core alive
    /// (the tray app's close-to-tray behavior). T23 reads the setting; T21
    /// always keeps the process.
    pub fn close_main(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.main_window.take() else {
            return;
        };
        if window
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
        {
            tracing::info!("main window closed; staying alive under QuitMode::Explicit");
        }
        cx.notify();
    }

    fn window_closed(&mut self, window_id: WindowId, cx: &mut Context<Self>) {
        if self
            .main_window
            .is_some_and(|window| window.window_id() == window_id)
        {
            self.main_window = None;
            tracing::info!("main window closed; keeping the process, tray and core alive");
        }
        if self
            .overlay_window
            .is_some_and(|window| window.window_id() == window_id)
        {
            self.overlay_window = None;
            tracing::info!("overlay window closed");
            // If a take is still active, recreate the overlay; otherwise it
            // stays closed until the next active phase.
            if self.snapshot.is_active() && !self.quitting {
                self.show_overlay(cx);
            }
        }
    }

    /// The one explicit quit path: remove the overlay and main window, stop
    /// the tray, then ask the core to stop capture, flush state, unpublish its
    /// door endpoint and release its lock; finally exit GPUI.
    pub fn quit(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        // Pending deferred opens must be discarded; their callbacks re-check
        // `quitting`, and clearing the scheduled flags keeps the host state
        // honest in the meantime.
        self.main_open_scheduled = false;
        self.overlay_open_scheduled = false;
        tracing::info!(
            "explicit quit: removing windows, stopping the tray and shutting down the core"
        );
        self.hide_overlay(cx);
        if let Some(window) = self.main_window.take() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
        if let Some(mut tray) = self.tray.take() {
            tray.shutdown();
        }
        self.core.shutdown();
        tracing::info!("shutdown complete; exiting");
        cx.quit();
    }

    // ---- read side, for the views and the headless probes -----------------

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    pub fn snapshot(&self) -> &CoreSnapshot {
        &self.snapshot
    }

    pub fn partial(&self) -> Option<&str> {
        self.partial.as_deref()
    }

    pub fn level(&self) -> &[f32] {
        &self.level
    }

    pub fn tray_phase(&self) -> TrayPhase {
        TrayPhase::from_core(self.snapshot.phase)
    }

    pub fn overlay_policy(&self) -> &OverlayPolicy {
        &self.overlay_policy
    }

    pub fn overlay_error(&self) -> Option<&str> {
        self.overlay_error.as_deref()
    }

    pub fn tray_status(&self) -> &TrayStatus {
        &self.tray_status
    }

    pub fn main_window(&self) -> Option<AnyWindowHandle> {
        self.main_window
    }

    pub fn overlay_window(&self) -> Option<AnyWindowHandle> {
        self.overlay_window
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    /// Headless-probe seam: simulate an overlay input-region clear failure so
    /// the probe can assert that the newly opened layer is removed and the
    /// overlay is recorded unavailable. Production never calls this.
    #[doc(hidden)]
    pub fn simulate_overlay_input_region_failure(&mut self, fail: bool) {
        self.overlay_input_region_failure = fail;
    }

    /// A one-line summary of the overlay's state for the placeholder window.
    pub fn overlay_status_label(&self) -> String {
        if self.overlay_window.is_some() {
            return "shown (layer-shell, non-focusing)".into();
        }
        if let OverlayPolicy::Disabled(reason) = &self.overlay_policy {
            return format!("disabled: {reason}");
        }
        if let Some(error) = &self.overlay_error {
            return format!("unavailable: {error}");
        }
        "hidden (ready for layer-shell)".into()
    }
}

/// Open the main window outside any `Host` lease. `gpui_kit::open_window`
/// renders the new view synchronously, and the view reads the host, so the
/// caller must not be inside `host.update`.
fn open_main_window(host: &Entity<Host>, cx: &mut App) -> anyhow::Result<AnyWindowHandle> {
    let bounds = Bounds::centered(None, size(px(820.), px(600.)), cx);
    let mut options = main_window_options();
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    let view_host = host.clone();
    let (window, _view) = gpui_kit::open_window(options, cx, move |_window, cx| {
        let view_host = view_host.clone();
        cx.new(move |cx| MainWindow::new(view_host, cx))
    })?;
    Ok(window)
}

/// Open the layer-shell overlay outside any `Host` lease and make it
/// input-transparent. A missing layer-shell protocol, a failed creation or a
/// failed input-region clear is an error; a newly created window is removed
/// before returning the error (a mapped layer with the default full input
/// region could swallow pointer input), and no focusable fallback window is
/// ever opened.
fn open_overlay_window(
    host: &Entity<Host>,
    cx: &mut App,
    simulate_input_region_failure: bool,
) -> anyhow::Result<AnyWindowHandle> {
    let Some(options) = overlay::overlay_window_options() else {
        anyhow::bail!("layer-shell window kind unavailable");
    };
    let view_host = host.clone();
    let (window, _view) = gpui_kit::open_window(options, cx, move |_window, cx| {
        let view_host = view_host.clone();
        cx.new(move |cx| OverlayView::new(view_host, cx))
    })?;
    // The overlay is not interactive: clear its input region so pointer input
    // passes through the surface (not just the transparent pixels). `None`
    // would mean "the whole surface".
    let empty: &[gpui::Bounds<gpui::Pixels>] = &[];
    let cleared = if simulate_input_region_failure {
        Err(anyhow::anyhow!(
            "overlay input region could not be cleared: simulated failure"
        ))
    } else {
        window
            .update(cx, |_, window, _| window.set_input_region(Some(empty)))
            .map_err(|error| anyhow::anyhow!("overlay input region could not be cleared: {error}"))
    };
    if let Err(error) = cleared {
        if let Err(remove_error) = window.update(cx, |_, window, _| window.remove_window()) {
            tracing::warn!(
                "could not remove the overlay after its input region failed: {remove_error}"
            );
        }
        return Err(error);
    }
    Ok(window)
}

/// The main window's options, so the headless probes can assert the identity
/// the desktop entry matches.
pub fn main_window_options() -> WindowOptions {
    WindowOptions {
        app_id: Some("warp-scribe".into()),
        titlebar: Some(TitlebarOptions {
            title: Some("Warp Scribe".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_parses_background_and_ignores_unknown_args() {
        let launch = Launch::parse([
            std::ffi::OsString::from("--background"),
            std::ffi::OsString::from("--ignored"),
        ]);
        assert!(launch.background);
        let bare = Launch::parse([std::ffi::OsString::from("--ignored")]);
        assert!(!bare.background);
    }

    #[test]
    fn the_main_window_identity_matches_the_desktop_entry() {
        let options = main_window_options();
        assert_eq!(options.app_id.as_deref(), Some("warp-scribe"));
        let titlebar = options.titlebar.expect("a normal window has a titlebar");
        assert_eq!(titlebar.title.as_deref(), Some("Warp Scribe"));
    }

    #[test]
    fn tray_status_labels_are_honest_about_unavailability() {
        assert_eq!(TrayStatus::Off.label(), "off");
        assert_eq!(TrayStatus::Starting.label(), "starting");
        assert_eq!(TrayStatus::Ready.label(), "registered");
        assert_eq!(
            TrayStatus::Unavailable("no watcher".into()).label(),
            "unavailable: no watcher"
        );
    }
}
