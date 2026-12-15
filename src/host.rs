//! The probe's app-level host: one entity owns the windows, the overlay, the
//! door, the tray link and the phase state, so closing the main window frees
//! the window while the process and tray stay alive.
//!
//! Two rules shape this module:
//!
//! - **The main window is just a view.** Closing it removes the window and
//!   clears the handle; it never asks the application to quit. Under
//!   `QuitMode::Explicit`, only [`Host::quit`] ends the process.
//! - **Window-closed callbacks only post events.** GPUI fires
//!   `on_window_closed` inside `update_window`; updating the host entity from
//!   there while the host is already leased (e.g. an overlay hide started
//!   from a host update) would re-enter the entity. The callback sends an
//!   [`AppEvent::WindowClosed`] that the foreground pump drains on the main
//!   thread outside any host lease.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, TitlebarOptions, WindowBounds,
    WindowId, WindowOptions, px, size,
};

use crate::door::Door;
use crate::overlay::{self, OverlayPolicy, OverlayView};
use crate::tray::{Phase, TrayLink, TrayState};
use crate::ui::window::MainWindow;

/// How often the foreground pump drains cross-thread events. This GPUI does
/// not service cross-thread channel wakeups on foreground tasks, so the pump
/// polls on a background-executor timer (the suite's `pump.rs` pattern).
const POLL_INTERVAL: Duration = Duration::from_millis(40);

/// The probe's launch contract: `warp-scribe [--background]
/// [--probe-overlay-ms <ms>] [--version|-V]`. Unknown arguments are ignored so
/// a stale desktop shortcut never blocks the window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// Start in the tray without opening the main window (autostart's flag).
    pub background: bool,
    /// Probe-only live-check hook: show the overlay after startup and hide it
    /// again after this many milliseconds. Never used by a normal launch.
    pub probe_overlay_ms: Option<u64>,
}

impl Launch {
    /// Parse the arguments after argv[0]. `--version`/`-V` is answered before
    /// this runs, in `main`.
    pub fn parse<I>(args: I) -> Self
    where
        I: IntoIterator<Item = OsString>,
    {
        let mut launch = Self::default();
        let mut args = args
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned());
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--background" => launch.background = true,
                "--probe-overlay-ms" => {
                    launch.probe_overlay_ms = args.next().and_then(|value| value.parse().ok());
                }
                _ => {}
            }
        }
        launch
    }
}

/// Events from the tray thread, a second launch through the door, and GPUI's
/// window-closed callback. All are drained on the GPUI thread.
#[derive(Clone, Debug)]
pub enum AppEvent {
    /// Open (or raise) the main window: tray left click / menu row.
    Open,
    /// The same request, forwarded by a second normal launch through the
    /// door. Logged distinctly so the second-instance contract is visible.
    ForwardedOpen,
    ShowOverlay,
    HideOverlay,
    CyclePhase,
    /// Explicit quit: the only path that ends the process.
    Quit,
    /// A window closed; the host clears its handle but keeps running.
    WindowClosed(WindowId),
    TrayReady,
    TrayFailed(String),
}

/// The tray's state as the probe UI reports it.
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
/// use a temp data folder and turn the tray off.
pub struct HostConfig {
    pub data_dir: PathBuf,
    pub launch: Launch,
    pub overlay_policy: OverlayPolicy,
    pub events_tx: Sender<AppEvent>,
    pub events_rx: Receiver<AppEvent>,
    /// Start the real ksni tray. Headless probes pass `false`.
    pub start_tray: bool,
}

/// The app-level probe host.
pub struct Host {
    data_dir: PathBuf,
    launch: Launch,
    overlay_policy: OverlayPolicy,
    overlay_error: Option<String>,
    door: Option<Door>,
    tray: Option<TrayLink>,
    tray_status: TrayStatus,
    events_tx: Sender<AppEvent>,
    events_rx: Receiver<AppEvent>,
    main_window: Option<AnyWindowHandle>,
    overlay_window: Option<AnyWindowHandle>,
    main_open_scheduled: bool,
    overlay_open_scheduled: bool,
    phase: Phase,
    detail: String,
    forwarded_opens: u64,
    quitting: bool,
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

impl Host {
    /// Build the host: start the door and (unless disabled) the tray thread.
    /// No window opens here; `start` runs once the entity exists.
    pub fn new(config: HostConfig, _cx: &mut Context<Self>) -> Self {
        let HostConfig {
            data_dir,
            launch,
            overlay_policy,
            events_tx,
            events_rx,
            start_tray,
        } = config;

        let door = match Door::start(data_dir.clone(), events_tx.clone()) {
            Ok(door) => {
                tracing::info!("door listening on 127.0.0.1:{}", door.port());
                Some(door)
            }
            Err(error) => {
                tracing::warn!("door unavailable: {error}");
                None
            }
        };
        let (tray, tray_status) = if start_tray {
            (
                Some(TrayLink::spawn(events_tx.clone())),
                TrayStatus::Starting,
            )
        } else {
            (None, TrayStatus::Off)
        };

        Self {
            data_dir,
            launch,
            overlay_policy,
            overlay_error: None,
            door,
            tray,
            tray_status,
            events_tx,
            events_rx,
            main_window: None,
            overlay_window: None,
            main_open_scheduled: false,
            overlay_open_scheduled: false,
            phase: Phase::Idle,
            detail: "No transcript yet".into(),
            forwarded_opens: 0,
            quitting: false,
        }
    }

    /// Register the window-closed observer, spawn the foreground event pump,
    /// open the main window unless `--background`, and arm the probe overlay
    /// hook when requested.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        // Retain the host for the app lifetime (see HostRetainer): the tray
        // and door must still reach it after `--background` with no window.
        let retained = cx.entity();
        cx.set_global(HostRetainer { _host: retained });

        // Window closes are posted as events so a close triggered from inside
        // a host update can never re-enter the host entity.
        let events = self.events_tx.clone();
        cx.on_window_closed(move |_cx, window_id| {
            let _ = events.send(AppEvent::WindowClosed(window_id));
        })
        .detach();

        // Foreground pump: drain tray/door/window events on the GPUI thread.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let running = match this.update(cx, |host, cx| host.drain_events(cx)) {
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
            tracing::info!("started in the background: tray and door only, no main window");
        }

        if let Some(ms) = self.launch.probe_overlay_ms {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let _ = this.update(cx, |host, cx| host.show_overlay(cx));
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                let _ = this.update(cx, |host, cx| host.hide_overlay(cx));
                tracing::info!("probe overlay auto-hide after {ms} ms");
            })
            .detach();
        }
    }

    /// Open the main window, or raise the existing one. This is called for
    /// the initial normal launch, a tray click and a forwarded `open`.
    pub fn open_or_raise_main(&mut self, cx: &mut Context<Self>) {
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
            let opened = open_main_window(&host, cx);
            host.update(cx, |host, cx| {
                host.main_open_scheduled = false;
                match opened {
                    Ok(window) => {
                        host.main_window = Some(window);
                        tracing::info!("main window opened");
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
        if self.overlay_window.is_some() || self.overlay_open_scheduled {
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
            let opened = open_overlay_window(&host, cx);
            host.update(cx, |host, cx| {
                host.overlay_open_scheduled = false;
                match opened {
                    Ok(window) => {
                        host.overlay_window = Some(window);
                        host.overlay_error = None;
                        tracing::info!(
                            "overlay shown: layer-shell namespace {} (focus false, keyboard interactivity none)",
                            overlay::OVERLAY_NAMESPACE
                        );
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

    /// Close the main window while keeping the process alive (the tray app's
    /// close-to-tray behavior).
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

    /// Cycle the probe phase and push the new tooltip/icon state to the tray
    /// without waiting for D-Bus.
    pub fn cycle_phase(&mut self, cx: &mut Context<Self>) {
        self.set_phase(self.phase.next(), cx);
    }

    pub fn set_phase(&mut self, phase: Phase, cx: &mut Context<Self>) {
        self.phase = phase;
        self.push_tray_state();
        tracing::info!("phase: {}", phase.label());
        cx.notify();
    }

    /// The bounded last-transcript detail the tray tooltip shows; the real
    /// app feeds this from the core.
    pub fn set_detail(&mut self, detail: impl Into<String>, cx: &mut Context<Self>) {
        self.detail = detail.into();
        self.push_tray_state();
        cx.notify();
    }

    fn push_tray_state(&self) {
        if let Some(tray) = &self.tray {
            tray.set_state(TrayState {
                phase: self.phase,
                detail: self.detail.clone(),
            });
        }
    }

    /// Drain queued cross-thread events on the GPUI thread. Returns `false`
    /// once the host is quitting so the pump stops.
    pub fn drain_events(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        let mut running = true;
        while let Ok(event) = self.events_rx.try_recv() {
            if self.handle_event(event, cx) {
                changed = true;
            } else {
                running = false;
                break;
            }
        }
        if changed {
            cx.notify();
        }
        running && !self.quitting
    }

    fn handle_event(&mut self, event: AppEvent, cx: &mut Context<Self>) -> bool {
        match event {
            AppEvent::Open => {
                self.open_or_raise_main(cx);
                true
            }
            AppEvent::ForwardedOpen => {
                self.forwarded_opens += 1;
                tracing::info!("forwarded open received from a second launch");
                self.open_or_raise_main(cx);
                true
            }
            AppEvent::ShowOverlay => {
                self.show_overlay(cx);
                true
            }
            AppEvent::HideOverlay => {
                self.hide_overlay(cx);
                true
            }
            AppEvent::CyclePhase => {
                self.cycle_phase(cx);
                true
            }
            AppEvent::Quit => {
                self.quit(cx);
                false
            }
            AppEvent::WindowClosed(window_id) => {
                self.window_closed(window_id);
                true
            }
            AppEvent::TrayReady => {
                self.tray_status = TrayStatus::Ready;
                tracing::info!("tray registered with the StatusNotifier host");
                true
            }
            AppEvent::TrayFailed(reason) => {
                tracing::warn!("tray unavailable: {reason}");
                self.tray_status = TrayStatus::Unavailable(reason);
                true
            }
        }
    }

    fn window_closed(&mut self, window_id: WindowId) {
        if self
            .main_window
            .is_some_and(|window| window.window_id() == window_id)
        {
            self.main_window = None;
            tracing::info!("main window closed; keeping the process and tray alive");
        }
        if self
            .overlay_window
            .is_some_and(|window| window.window_id() == window_id)
        {
            self.overlay_window = None;
            tracing::info!("overlay window closed");
        }
    }

    /// The one explicit quit path: remove the overlay, stop the tray and the
    /// door (which retires its endpoint files), then ask GPUI to exit.
    pub fn quit(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        tracing::info!("explicit quit: removing the overlay, stopping the door and the tray");
        self.hide_overlay(cx);
        if let Some(mut tray) = self.tray.take() {
            tray.shutdown();
        }
        if let Some(door) = self.door.take() {
            door.shutdown();
        }
        cx.quit();
    }

    // ---- read side, for the views and the headless probes -----------------

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn detail(&self) -> &str {
        &self.detail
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

    pub fn forwarded_opens(&self) -> u64 {
        self.forwarded_opens
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    pub fn door_port(&self) -> Option<u16> {
        self.door.as_ref().map(Door::port)
    }

    /// A one-line summary of the overlay's state for the probe window.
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
/// input-transparent. A missing layer-shell protocol or a failed creation is
/// an error; no focusable fallback window is ever opened.
fn open_overlay_window(host: &Entity<Host>, cx: &mut App) -> anyhow::Result<AnyWindowHandle> {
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
    if let Err(error) = window.update(cx, |_, window, _| window.set_input_region(Some(empty))) {
        tracing::warn!("overlay input region could not be cleared: {error}");
    }
    Ok(window)
}

/// The probe's main window options, so the headless probe can assert the
/// identity the desktop entry matches.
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
    fn launch_parses_background_and_the_probe_overlay_hook() {
        let launch = Launch::parse([
            OsString::from("--background"),
            OsString::from("--probe-overlay-ms"),
            OsString::from("1500"),
            OsString::from("--ignored"),
        ]);
        assert!(launch.background);
        assert_eq!(launch.probe_overlay_ms, Some(1500));

        let bare = Launch::parse([OsString::from("--probe-overlay-ms"), OsString::from("nope")]);
        assert!(!bare.background);
        assert_eq!(bare.probe_overlay_ms, None);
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
