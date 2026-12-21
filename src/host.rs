//! The production app-level host: one retained entity owns the windows, the
//! overlay, the tray link and the last core snapshot.
//!
//! The headless core (controller, session, door and instance lock) lives in
//! `warp-scribe-core` (T19) behind [`CoreBackend`]; this entity never
//! constructs a session. It reads the cached snapshot, forwards tray/window
//! commands to the core and applies the resulting state to the tray, the
//! overlay and the main window on a timer pump.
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
//! - **Open windows outside `host.update`.** `gpui_kit::open_window` and
//!   `App::open_window` create the window on a later turn of the foreground
//!   loop (`Task<Result<..>>`), and the views read the host, so window creation
//!   is scheduled with `cx.defer` and awaited in a spawned foreground task
//!   after the entity lease ends. The handle is assigned only after the task
//!   resolves. The overlay is the exception to the kit opener: it uses raw
//!   `cx.open_window` so the kit `base::Root` presentation (opaque background
//!   and window border) is not painted around the rounded card on the layer
//!   surface.
//! - **Window-closed callbacks only post events.** GPUI fires
//!   `on_window_closed` inside `update_window`; posting a [`HostEvent`] and
//!   draining it on the pump avoids re-entering the host entity.
//! - **Poll, do not rely on foreground wakeups.** This GPUI does not service
//!   cross-thread channel wakeups on foreground tasks, so the pump polls on a
//!   background-executor timer.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, ClipboardItem, Context, Entity, Pixels, Point,
    Task, TitlebarOptions, WindowBounds, WindowId, WindowOptions, point, px, size,
};
use warp_scribe_core::autostart;
use warp_scribe_core::history::History;
use warp_scribe_core::onboarding;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::session::Phase;
use warp_scribe_core::settings::{Engine, InjectMode, Settings, SettingsSnapshot, WindowBox};
use warp_scribe_core::shortcut;
#[cfg(windows)]
use warp_scribe_core::shortcut::Shortcut;
#[cfg(target_os = "linux")]
use warp_scribe_core::snippet;
#[cfg(windows)]
use warp_scribe_core::windows_input::{GlobalHotkey, HotkeyConfig, HotkeySignal};

use crate::core_host::{
    CoreBackend, CoreCommand, CoreSnapshot, CoreUpdate, FinishOutcome, HeldPlayer,
    HistoryPasteReply, HostRequest, InsertOutcome, SettingsApplyResult,
};
use crate::hud::BANDS;
use crate::overlay::{self, OverlayMode, OverlayPolicy, OverlayView};
use crate::panel::{NoopServices, PanelServices};
use crate::tray::{TrayLink, TrayPhase, TrayState};
use crate::ui::window::MainWindow;

/// How often the foreground pump drains cross-thread events and polls the
/// core snapshot.
const POLL_INTERVAL: Duration = Duration::from_millis(40);

/// An active live overlay with no fresh core report for this long is treated
/// as overdue and hidden by the watchdog. A quiet session still heartbeats
/// every two seconds, so only a stalled core thread trips it.
pub const OVERLAY_WATCHDOG: Duration = Duration::from_secs(5);

/// A static but uneven meter for the Transcribing card when `reduce_motion`
/// is on: the animation stops, the state still reads as active.
const TRANSCRIBING_STATIC_BANDS: [f32; BANDS] = [
    0.3, 0.45, 0.65, 0.85, 0.65, 0.45, 0.3, 0.45, 0.65, 0.85, 0.65, 0.45, 0.3,
];

/// The indeterminate Transcribing animation. It is deliberately unrelated to
/// audio levels: a travelling wave across the thirteen bands, also driving the
/// five-dot card in `overlay.rs`.
fn transcribing_bands(elapsed: Duration) -> [f32; BANDS] {
    let seconds = elapsed.as_secs_f32();
    let mut bands = [0.0; BANDS];
    for (index, band) in bands.iter_mut().enumerate() {
        let wave = 0.5 + 0.5 * (seconds * 4.2 - index as f32 * 0.55).sin();
        *band = 0.15 + 0.85 * wave;
    }
    bands
}

/// How long the main window stays hidden before a history re-paste asks the
/// core to confirm the external target and insert. The delay gives the window
/// manager time to return focus to the previously focused external window.
pub const PASTE_HIDE_SETTLE: Duration = Duration::from_millis(150);

type PasteResult = Result<HistoryPasteReply, String>;
type PasteSlot = Arc<Mutex<Option<PasteResult>>>;

/// The suite's default main-window box (the family's 1500×960 design size),
/// used when no remembered box overlaps a display. The minimum is the
/// suite's 640×480 floor, also enforced by `Settings`' `WindowBox::sane`.
pub const DEFAULT_WINDOW_W: f32 = 1500.;
pub const DEFAULT_WINDOW_H: f32 = 960.;
pub const MIN_WINDOW_W: f32 = 640.;
pub const MIN_WINDOW_H: f32 = 480.;

/// The main window's rail sections. T22 owns the shell; T25 fills History,
/// T30/T31 fill Settings and T32 adds the first-run Onboarding route (not a
/// rail item: opened at start for an incomplete fresh HOME and from Settings
/// when the owner wants to run setup again).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainSection {
    #[default]
    History,
    Settings,
    About,
    Onboarding,
}

impl MainSection {
    /// Parse the `WARP_SCRIBE_PAGE` capture hook (case-insensitive).
    pub fn from_capture_hook(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("settings") => Self::Settings,
            Some("about") => Self::About,
            Some("onboarding") => Self::Onboarding,
            _ => Self::History,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Settings => "settings",
            Self::About => "about",
            Self::Onboarding => "onboarding",
        }
    }
}

/// The real app locations the host uses for the window box and autostart.
/// Headless probes pass a scratch `HOME`/XDG root here; `None` disables both
/// (the fake-core surfaces probes that only exercise window/tray/overlay
/// state).
#[derive(Clone, Debug)]
pub struct HostEnvironment {
    pub env: Env,
    pub paths: Paths,
    /// The GUI executable the autostart entry launches.
    pub executable: PathBuf,
}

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
    /// Open the main window at the History section (tray menu).
    OpenHistory,
    /// Open the main window at the Settings section (tray menu).
    OpenSettings,
    Start,
    Stop,
    Toggle,
    /// T26: retry the newest failed take.
    RetryLast,
    /// T27: release the media players the last take is holding.
    MediaResume,
    /// Explicit quit: the only path that ends the process.
    Quit,
    /// A compositor/WM close request for the main window. Applied on the pump
    /// so it follows the same close-to-tray / explicit-quit decision as the
    /// titlebar close without freeing the surface inside the platform event.
    CloseMain,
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
    /// The real app locations for window-box persistence and autostart; `None`
    /// in probes that do not exercise disk state.
    pub environment: Option<HostEnvironment>,
    /// The capture-hook initial section (`WARP_SCRIBE_PAGE`) or History.
    pub initial_section: MainSection,
    /// Whether the About licence dialog starts open (`WARP_SCRIBE_LICENSE=1`).
    pub initial_license_open: bool,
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
    core: Arc<dyn CoreBackend>,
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
    environment: Option<HostEnvironment>,
    /// Windows production opt-in for the real HKCU Run side effect. Probes
    /// construct `Host` with scratch paths and this stays false, so no test
    /// can create or remove the user's real autostart value. `main` enables
    /// it explicitly for the shipped GUI. Linux keeps its existing XDG path
    /// and does not need this switch.
    #[cfg(windows)]
    autostart_enabled: bool,
    /// The production Windows `RegisterHotKey` registration. Headless probes
    /// never enable it, so a test cannot register a real global hot key. The
    /// owning host restarts it when the idle `shortcut` setting changes.
    #[cfg(windows)]
    hotkey: Option<GlobalHotkey>,
    #[cfg(windows)]
    hotkey_shortcut: Option<Shortcut>,
    #[cfg(windows)]
    hotkey_enabled: bool,
    /// A readable sentence when Windows refused the shortcut registration;
    /// the Settings row shows it beside the selected shortcut.
    shortcut_error: Option<String>,
    settings: Settings,
    settings_snapshot: Option<SettingsSnapshot>,
    settings_notice: Option<String>,
    settings_error: Option<String>,
    /// The last window box sent to the core. A rejected write is not retried
    /// every pump tick; the next actual move tries again.
    window_box_attempt: Option<WindowBox>,
    section: MainSection,
    license_open: bool,
    /// Whether the one-time onboarding marker says setup is complete; `None`
    /// when the host has no data folder (headless probes that only exercise
    /// window/tray/overlay state).
    onboarding_complete: Option<bool>,
    /// The T30–T32 panel operations; default no-op for headless probes, set to
    /// [`crate::panel::ProductionServices`] by `main` before `start`.
    panel_services: Arc<dyn PanelServices>,
    overlay_mode: OverlayMode,
    overlay_until: Option<Instant>,
    /// Overlay-mode result text shown on the interactive result card.
    overlay_result: Option<String>,
    /// Overlay mode collapsed to the microphone-only button after the timeout.
    overlay_collapsed: bool,
    /// Deadline after which the finished overlay-mode card collapses; the
    /// deadline is reset when the user clicks the microphone to expand again.
    overlay_collapse_at: Option<Instant>,
    /// The bottom-centre anchor remembered after the microphone is dragged to
    /// another screen position. `None` keeps the default bottom-centre spot.
    overlay_anchor: Option<overlay::OverlayAnchor>,
    /// The bottom-centre position Windows actually applied, in logical units.
    /// Dragging uses this measured anchor so it follows the pointer exactly.
    overlay_native_anchor: Option<overlay::OverlayAnchor>,
    /// Left-button press on the collapsed microphone: a still pointer is a
    /// click that expands the card, movement past the threshold is a drag.
    overlay_mic_press: Option<OverlayMicPress>,
    /// The local `Transcribing…` cancel X was clicked and the core has not
    /// yet left Finalising; ignore duplicate clicks during that window.
    overlay_cancel_pending: bool,
    /// Last native window layout applied (size, card bounds, interactivity).
    overlay_layout_applied: Option<overlay::OverlayLayout>,
    /// Last custom microphone anchor applied natively (`None` = default spot).
    overlay_anchor_applied: Option<overlay::OverlayAnchor>,
    /// The overlay's New dictation/microphone click asked the core to start;
    /// a second click is ignored until the phase changes or a short guard
    /// expires.
    overlay_start_pending: bool,
    overlay_start_at: Option<Instant>,
    /// When the active overlay last heard a fresh core report (phase/status
    /// change, partial, level, outcome or heartbeat).
    overlay_report_at: Option<Instant>,
    /// Monotonic origin for the indeterminate Transcribing animation.
    animation_start: Instant,
    /// The watchdog has hidden the active overlay until the core reports
    /// again; the phase itself is unchanged.
    overlay_stale: bool,
    /// A creation/policy failure for this mode is not retried every pump;
    /// the next phase/settings change clears it.
    overlay_failed_mode: Option<OverlayMode>,
    pending_delivery: bool,
    snapshot: CoreSnapshot,
    partial: Option<String>,
    level: f32,
    target_bands: [f32; BANDS],
    displayed_bands: [f32; BANDS],
    /// T25 history re-paste orchestration: the window hides, the external
    /// target settles, then the core's target-verified paste runs off the UI
    /// thread and its safe outcome is kept for the reopened History view.
    paste_in_flight: bool,
    paste_id: Option<String>,
    paste_ready_at: Option<Instant>,
    paste_slot: Option<PasteSlot>,
    paste_outcome: Option<String>,
    paste_notice: Option<String>,
    paste_error: Option<String>,
    /// Last observed `(entry count, newest entry id)` of the shared history
    /// document: the pump compares it so external mutations (CLI clear,
    /// controller append/delete) repaint the open History view.
    history_signature: Option<(usize, Option<String>)>,
    quitting: bool,
}

#[derive(Clone, Copy, Debug)]
struct OverlayMicPress {
    grab: (f32, f32),
    moved: bool,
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
            environment,
            initial_section,
            initial_license_open,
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
            core: Arc::from(core),
            tray,
            tray_status,
            events_tx,
            events_rx,
            main_window: None,
            overlay_window: None,
            main_open_scheduled: false,
            overlay_open_scheduled: false,
            overlay_input_region_failure: false,
            environment,
            #[cfg(windows)]
            autostart_enabled: false,
            #[cfg(windows)]
            hotkey: None,
            #[cfg(windows)]
            hotkey_shortcut: None,
            #[cfg(windows)]
            hotkey_enabled: false,
            shortcut_error: None,
            settings: Settings::default(),
            settings_snapshot: None,
            settings_notice: None,
            settings_error: None,
            window_box_attempt: None,
            section: if initial_license_open {
                MainSection::About
            } else {
                initial_section
            },
            license_open: initial_license_open,
            onboarding_complete: None,
            panel_services: Arc::new(NoopServices),
            overlay_mode: OverlayMode::Hidden,
            overlay_until: None,
            overlay_result: None,
            overlay_collapsed: false,
            overlay_collapse_at: None,
            overlay_anchor: None,
            overlay_native_anchor: None,
            overlay_mic_press: None,
            overlay_cancel_pending: false,
            overlay_layout_applied: None,
            overlay_anchor_applied: None,
            overlay_start_pending: false,
            overlay_start_at: None,
            overlay_report_at: None,
            animation_start: Instant::now(),
            overlay_stale: false,
            overlay_failed_mode: None,
            pending_delivery: false,
            snapshot: CoreSnapshot::default(),
            partial: None,
            level: 0.0,
            target_bands: [0.0; BANDS],
            displayed_bands: [0.0; BANDS],
            paste_in_flight: false,
            paste_id: None,
            paste_ready_at: None,
            paste_slot: None,
            paste_outcome: None,
            paste_notice: None,
            paste_error: None,
            history_signature: None,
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

        // The first-run route is decided once at launch: a fresh HOME (no
        // completion marker) opens Onboarding instead of History, unless a
        // capture hook explicitly asked for another section. Completed users
        // go straight to History and never see the flow again.
        self.onboarding_complete = self
            .environment
            .as_ref()
            .map(|environment| onboarding::is_complete(&environment.paths));
        if self.onboarding_complete == Some(false)
            && self.section == MainSection::History
            && !self.license_open
        {
            self.section = MainSection::Onboarding;
        }

        // Settings first: the main window opens with the remembered box and
        // the tray/overlay know show_popup / reduce_motion before the first
        // frame. The autostart entry is reconciled on every start.
        if let Some(snapshot) = self.core.settings_snapshot() {
            self.apply_settings_snapshot(snapshot, cx);
        } else {
            self.reconcile_autostart();
        }
        // Seed the history signature before the first window draws so only
        // later external mutations trigger a History repaint.
        self.history_signature = self.current_history_signature();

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

        // Drain live updates first: this also drains the door's settings
        // events and queues host requests, so an `open`/`quit` relayed by the
        // CLI in this tick is handled immediately below.
        let updates = self.core.take_updates();
        let mut core_activity = false;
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

        for update in updates {
            match update {
                CoreUpdate::Partial(text) => {
                    self.partial = text
                        .map(|text| overlay::safe_partial(&text))
                        .filter(|text| !text.is_empty());
                    changed = true;
                    core_activity = true;
                }
                CoreUpdate::Level(frame) => {
                    self.level = frame.level.clamp(0.0, 1.0);
                    self.target_bands = frame.bands;
                    changed = true;
                    core_activity = true;
                }
                CoreUpdate::Outcome(outcome) => {
                    self.handle_finish_outcome(outcome, cx);
                    changed = true;
                    core_activity = true;
                }
                CoreUpdate::Heartbeat => {
                    core_activity = true;
                }
                CoreUpdate::SettingsUpdated(snapshot) => {
                    self.apply_settings_snapshot(snapshot, cx);
                    changed = true;
                }
                CoreUpdate::SettingsApplied(result) => {
                    self.handle_settings_applied(result, cx);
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
        let now = cx.background_executor().now();
        if core_activity && self.overlay_mode.is_active() {
            self.overlay_report_at = Some(now);
            if self.overlay_stale {
                self.overlay_stale = false;
                changed = true;
            }
        }
        if self.advance_overlay(now, cx) {
            changed = true;
        }
        if self.advance_history_paste(now, cx) {
            changed = true;
        }
        if self.track_window_box(cx) {
            changed = true;
        }
        if self.track_history() {
            changed = true;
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
            HostEvent::OpenHistory => {
                self.section = MainSection::History;
                self.license_open = false;
                self.open_or_raise_main(cx);
                true
            }
            HostEvent::OpenSettings => {
                self.section = MainSection::Settings;
                self.license_open = false;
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
            HostEvent::RetryLast => {
                if self.core.retry_last() {
                    tracing::info!("tray requested retry of the last failed take");
                } else {
                    tracing::warn!("retry-last was refused by the core");
                }
                true
            }
            HostEvent::MediaResume => {
                if self.core.resume_media() {
                    tracing::info!("tray requested media resume");
                } else {
                    tracing::warn!("media-resume was refused by the core");
                }
                true
            }
            HostEvent::Quit => {
                self.quit(cx);
                false
            }
            HostEvent::CloseMain => {
                self.close_main(cx);
                !self.quitting
            }
            HostEvent::WindowClosed(window_id) => {
                self.window_closed(window_id, cx);
                !self.quitting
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
        let now = cx.background_executor().now();
        let phase_changed = self.snapshot.phase != snapshot.phase;
        let previous_error = self.snapshot.last_error.clone();
        let snapshot_partial = snapshot.partial.clone();
        self.snapshot = snapshot;
        if phase_changed {
            // Phase words only: never a transcript or a key.
            tracing::info!("core phase: {}", self.snapshot.phase);
        }

        match self.snapshot.phase {
            Phase::Connecting | Phase::Recording | Phase::Finalising => {
                let new_take = !self.overlay_mode.is_active();
                if phase_changed || new_take {
                    self.overlay_failed_mode = None;
                }
                if new_take {
                    self.pending_delivery = false;
                    self.partial = None;
                    self.level = 0.0;
                    self.target_bands = [0.0; BANDS];
                    self.displayed_bands = [0.0; BANDS];
                    self.overlay_result = None;
                    self.overlay_collapsed = false;
                    self.overlay_collapse_at = None;
                    self.overlay_mic_press = None;
                    self.overlay_cancel_pending = false;
                    self.overlay_start_pending = false;
                    self.overlay_start_at = None;
                }
                self.overlay_until = None;
                self.overlay_mode = OverlayMode::from_phase(self.snapshot.phase);
                if matches!(self.snapshot.phase, Phase::Connecting | Phase::Finalising) {
                    // The old HUD cleared partial text and the meter when the
                    // take moved from live listening to finalising.
                    self.partial = None;
                    self.target_bands = [0.0; BANDS];
                    self.displayed_bands = [0.0; BANDS];
                }
            }
            Phase::Idle => {
                self.overlay_mic_press = None;
                self.overlay_cancel_pending = false;
                if self.pending_delivery {
                    self.finalize_delivery(now);
                } else if self.overlay_mode.is_active() {
                    // A take that ended without a delivered/empty callback
                    // (for example a cancelled connecting attempt) leaves no
                    // stale active card. In overlay mode it settles back to
                    // the persistent microphone instead of disappearing.
                    self.overlay_mode = OverlayMode::Hidden;
                    self.overlay_until = None;
                    self.partial = None;
                    self.level = 0.0;
                    self.target_bands = [0.0; BANDS];
                    self.displayed_bands = [0.0; BANDS];
                    self.overlay_result = None;
                    self.overlay_collapsed = false;
                    self.overlay_collapse_at = None;
                }
                if self.settings.inject == InjectMode::Overlay
                    && matches!(self.overlay_mode, OverlayMode::Hidden)
                {
                    self.enter_idle_mic();
                }
            }
            Phase::Error => {
                self.overlay_mic_press = None;
                self.overlay_cancel_pending = false;
                let new_failure = phase_changed || self.snapshot.last_error != previous_error;
                if new_failure {
                    self.overlay_failed_mode = None;
                    // A retry started from an error card that failed again
                    // must leave the buttons immediately usable; waiting for
                    // the one-second orphan guard would otherwise swallow the
                    // next New dictation click.
                    self.overlay_start_pending = false;
                    self.overlay_start_at = None;
                    let message = overlay::safe_error(self.snapshot.last_error.as_deref());
                    match &mut self.overlay_mode {
                        OverlayMode::Error { message: existing } => {
                            *existing = message;
                        }
                        _ => self.start_finished(OverlayMode::Error { message }, now),
                    }
                } else if let OverlayMode::Error { message } = &mut self.overlay_mode {
                    // Later snapshots while the phase is still Error (for
                    // example a held-player release) only refresh the card's
                    // safe sentence. A card that already dismissed on its
                    // timer stays dismissed; it must not re-show.
                    if let Some(error) = self.snapshot.last_error.as_deref() {
                        let safe = overlay::safe_error(Some(error));
                        if *message == overlay::SAFE_ERROR_FALLBACK && safe != *message {
                            *message = safe;
                        }
                    }
                }
            }
        }

        if matches!(self.snapshot.phase, Phase::Recording) {
            if let Some(partial) = snapshot_partial {
                let safe = overlay::safe_partial(&partial);
                if !safe.is_empty() {
                    self.partial = Some(safe);
                }
            }
        } else if !self.overlay_mode.is_active() {
            self.partial = None;
        }

        if self.overlay_mode.is_active() {
            self.overlay_report_at = Some(now);
            self.overlay_stale = false;
        } else {
            self.overlay_report_at = None;
            self.overlay_stale = false;
        }

        self.push_tray_state();
        self.sync_overlay(cx);
        cx.notify();
    }

    /// Handle one finish callback from the session effects. `Delivered` only
    /// marks the pending outcome; the card is chosen when the phase reaches
    /// idle so `last_outcome` can distinguish Committed (Done) from Copied.
    fn handle_finish_outcome(&mut self, outcome: FinishOutcome, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        match outcome {
            FinishOutcome::Delivered => {
                self.pending_delivery = true;
                if self.snapshot.phase == Phase::Idle {
                    self.finalize_delivery(now);
                }
            }
            FinishOutcome::NoSpeech => {
                self.pending_delivery = false;
                self.start_finished(OverlayMode::NoSpeech, now);
            }
            FinishOutcome::Error { message } => {
                self.pending_delivery = false;
                let source = if message.trim().is_empty() {
                    self.snapshot.last_error.as_deref()
                } else {
                    Some(message.as_str())
                };
                self.start_finished(
                    OverlayMode::Error {
                        message: overlay::safe_error(source),
                    },
                    now,
                );
            }
        }
    }

    fn finalize_delivery(&mut self, now: Instant) {
        if !self.pending_delivery {
            return;
        }
        self.pending_delivery = false;
        let mode = if self.settings.inject == InjectMode::Overlay {
            OverlayMode::OverlayResult
        } else {
            match self.snapshot.last_outcome {
                Some(InsertOutcome::Copied) => OverlayMode::Copied,
                _ => OverlayMode::Done,
            }
        };
        self.start_finished(mode, now);
    }

    fn start_finished(&mut self, mode: OverlayMode, now: Instant) {
        let overlay_mode = self.settings.inject == InjectMode::Overlay && mode.is_finished();
        if overlay_mode {
            let secs = self.settings.overlay_collapse_secs.max(1);
            self.overlay_collapse_at = Some(now + Duration::from_secs(secs));
            self.overlay_until = None;
            self.overlay_collapsed = false;
            self.overlay_result = if matches!(mode, OverlayMode::OverlayResult) {
                self.snapshot.last_transcript.clone()
            } else {
                None
            };
        } else {
            self.overlay_until = mode.finished_duration().map(|duration| now + duration);
            self.overlay_collapse_at = None;
            self.overlay_collapsed = false;
            self.overlay_result = None;
        }
        self.overlay_mic_press = None;
        self.overlay_cancel_pending = false;
        self.overlay_start_pending = false;
        self.overlay_start_at = None;
        self.overlay_mode = mode;
        self.overlay_report_at = None;
        self.overlay_stale = false;
        self.pending_delivery = false;
        self.partial = None;
        self.level = 0.0;
        self.target_bands = [0.0; BANDS];
        self.displayed_bands = [0.0; BANDS];
    }

    /// Expire finished cards and interpolate the real audio bands for motion
    /// (snap immediately when `reduce_motion` is on). Returns whether anything
    /// the view draws changed.
    fn advance_overlay(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        if self.overlay_start_pending
            && self
                .overlay_start_at
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(1))
        {
            self.overlay_start_pending = false;
            self.overlay_start_at = None;
            changed = true;
        }
        if self.overlay_mode.is_active() {
            if self.overlay_report_at.is_none() {
                self.overlay_report_at = Some(now);
            }
            let overdue = self
                .overlay_report_at
                .is_some_and(|last| now.saturating_duration_since(last) >= OVERLAY_WATCHDOG);
            if overdue && !self.overlay_stale {
                self.overlay_stale = true;
                self.overlay_until = None;
                self.partial = None;
                self.level = 0.0;
                self.target_bands = [0.0; BANDS];
                self.displayed_bands = [0.0; BANDS];
                tracing::warn!(
                    "overlay watchdog: hiding the active card after {}s without a core report",
                    OVERLAY_WATCHDOG.as_secs()
                );
                changed = true;
            }
        }
        if self.overlay_collapse_at.is_some_and(|at| {
            now >= at && self.overlay_mic_press.is_none() && !self.overlay_collapsed
        }) {
            self.overlay_collapsed = true;
            changed = true;
        }
        if self.overlay_until.is_some_and(|until| now >= until) {
            self.overlay_until = None;
            if self.overlay_mode.is_finished() {
                self.overlay_mode = OverlayMode::Hidden;
                self.partial = None;
                self.level = 0.0;
                self.target_bands = [0.0; BANDS];
                self.displayed_bands = [0.0; BANDS];
                changed = true;
            }
        }

        match self.overlay_mode {
            OverlayMode::Listening => {
                let before = self.displayed_bands;
                if self.settings.reduce_motion {
                    // Reduce motion: no animated voice display; the bars show
                    // the latest real frame as it arrives.
                    self.displayed_bands = self.target_bands;
                } else {
                    for (index, displayed) in self.displayed_bands.iter_mut().enumerate() {
                        let target = self.target_bands[index];
                        let mut next = *displayed + (target - *displayed) * 0.35;
                        if (target - next).abs() < 0.002 {
                            next = target;
                        }
                        *displayed = next.clamp(0.0, 1.0);
                    }
                }
                if before != self.displayed_bands {
                    changed = true;
                }
            }
            OverlayMode::Transcribing if !self.overlay_stale => {
                let before = self.displayed_bands;
                self.displayed_bands = if self.settings.reduce_motion {
                    TRANSCRIBING_STATIC_BANDS
                } else {
                    transcribing_bands(now.saturating_duration_since(self.animation_start))
                };
                if before != self.displayed_bands {
                    changed = true;
                }
            }
            _ => {
                if self.displayed_bands.iter().any(|band| *band != 0.0) {
                    self.displayed_bands = [0.0; BANDS];
                    changed = true;
                }
            }
        }

        let wanted = self.overlay_should_show();
        if !wanted {
            if self.overlay_window.is_some() || self.overlay_open_scheduled {
                self.hide_overlay(cx);
                changed = true;
            }
        } else if self.overlay_window.is_none()
            && !self.overlay_open_scheduled
            && self.overlay_failed_mode.as_ref() != Some(&self.overlay_mode)
        {
            self.show_overlay(cx);
            changed = true;
        }
        self.sync_overlay_layout(cx);
        changed
    }

    /// Whether a layer-shell overlay should currently be mapped.
    fn overlay_should_show(&self) -> bool {
        !self.quitting
            && self.settings.show_popup
            && self.overlay_mode.is_visible()
            && !self.overlay_stale
    }

    fn sync_overlay(&mut self, cx: &mut Context<Self>) {
        if self.overlay_should_show()
            && self.overlay_failed_mode.as_ref() != Some(&self.overlay_mode)
        {
            if self.overlay_window.is_none() && !self.overlay_open_scheduled {
                self.show_overlay(cx);
            }
        } else {
            self.hide_overlay(cx);
        }
    }

    fn overlay_actionable(&self) -> bool {
        self.settings.inject == InjectMode::Overlay && self.overlay_mode.is_overlay_actionable()
    }

    /// Enter the persistent-overlay standby state: a collapsed microphone with
    /// no pending result. It appears as soon as overlay injection is selected
    /// and after a take or transcription ends without a result card.
    fn enter_idle_mic(&mut self) {
        self.overlay_mode = OverlayMode::IdleMic;
        self.overlay_until = None;
        self.overlay_result = None;
        self.overlay_collapsed = true;
        self.overlay_collapse_at = None;
        self.overlay_mic_press = None;
        self.overlay_start_pending = false;
        self.overlay_start_at = None;
        self.overlay_cancel_pending = false;
        self.overlay_report_at = None;
        self.overlay_stale = false;
        self.pending_delivery = false;
        self.partial = None;
        self.level = 0.0;
        self.target_bands = [0.0; BANDS];
        self.displayed_bands = [0.0; BANDS];
    }

    /// Whether the visible microphone is currently a gesture target: either
    /// the standby microphone or the collapsed form of a finished card.
    fn overlay_mic_target(&self) -> bool {
        self.settings.inject == InjectMode::Overlay
            && (matches!(self.overlay_mode, OverlayMode::IdleMic)
                || (self.overlay_mode.is_overlay_actionable() && self.overlay_collapsed))
    }

    fn desired_overlay_layout(&self) -> overlay::OverlayLayout {
        overlay::overlay_layout_for(
            &self.overlay_mode,
            self.settings.inject == InjectMode::Overlay,
            self.overlay_collapsed,
            self.settings.engine == Engine::Whisper,
        )
    }

    /// Apply the current window size, card bounds and pointer interactivity to
    /// the mapped overlay. Normal modes keep the transparent 520×124
    /// click-through surface; overlay mode's finished card/microphone are
    /// resized, bottom-centred and made pointer-interactive without asking for
    /// keyboard focus. The last applied layout is cached so the 40 ms pump does
    /// not touch native window state unless something actually changed.
    fn sync_overlay_layout(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.overlay_window else {
            return;
        };
        let desired = self.desired_overlay_layout();
        let anchor = self.overlay_anchor;
        if self.overlay_layout_applied == Some(desired) && self.overlay_anchor_applied == anchor {
            return;
        }
        self.overlay_layout_applied = Some(desired);
        self.overlay_anchor_applied = anchor;
        #[cfg(target_os = "windows")]
        {
            if cx.is_test() {
                let _ = window.update(cx, |_, window, cx| {
                    window.resize(desired.window_size());
                    window.bounds_changed(cx);
                });
            } else {
                // Never resize/restyle the Windows overlay from inside a GPUI
                // update. The synchronous WM_MOVE/WM_SIZE/WM_SHOWWINDOW
                // callbacks would try to re-enter the already borrowed App
                // (and an overlay hover listener would ask GPUI to update the
                // very window it is currently dispatching: "window not
                // found"). Queue a foreground task: it reads the raw HWND in a
                // short update, releases the lease, then calls Win32.
                cx.spawn(async move |host, cx| {
                    if !host
                        .read_with(cx, |host, _| {
                            host.overlay_window == Some(window)
                                && host.overlay_layout_applied == Some(desired)
                                && host.overlay_anchor_applied == anchor
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let hwnd = match window.update(cx, |_, window, _| {
                        crate::overlay_windows::overlay_window_hwnd(window)
                    }) {
                        Ok(Ok(hwnd)) => hwnd,
                        Ok(Err(error)) => {
                            tracing::warn!("overlay layout could not read the native HWND: {error}");
                            return;
                        }
                        Err(error) => {
                            if host
                                .read_with(cx, |host, _| host.overlay_window == Some(window))
                                .unwrap_or(false)
                            {
                                tracing::warn!(
                                    "overlay layout window update failed: {error}"
                                );
                            }
                            return;
                        }
                    };
                    // The handle lookup released the App borrow. Apply the
                    // native layout outside any GPUI update so event callbacks
                    // can schedule the shown frame normally.
                    if !host
                        .read_with(cx, |host, _| {
                            host.overlay_window == Some(window)
                                && host.overlay_layout_applied == Some(desired)
                                && host.overlay_anchor_applied == anchor
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    match crate::overlay_windows::apply_overlay_hwnd_layout(
                        hwnd,
                        desired.interactive,
                        desired.window_width,
                        desired.window_height,
                        anchor,
                    ) {
                        Ok(applied) => {
                            let measured_anchor = applied.logical_anchor();
                            let _ = host.update(cx, |host, _| {
                                if host.overlay_window == Some(window)
                                    && host.overlay_layout_applied == Some(desired)
                                    && host.overlay_anchor_applied == anchor
                                {
                                    host.overlay_native_anchor = Some(measured_anchor);
                                    tracing::info!(
                                        "overlay layout: {:.0}x{:.0} logical, interactive={}, at ({}, {}) {}x{} physical px{}",
                                        desired.window_width,
                                        desired.window_height,
                                        desired.interactive,
                                        applied.placement.x,
                                        applied.placement.y,
                                        applied.placement.width,
                                        applied.placement.height,
                                        if anchor.is_some() { " (dragged anchor)" } else { " (bottom-centre)" },
                                    );
                                }
                            });
                        }
                        Err(error) => {
                            if host
                                .read_with(cx, |host, _| {
                                    host.overlay_window == Some(window)
                                        && host.overlay_layout_applied == Some(desired)
                                        && host.overlay_anchor_applied == anchor
                                })
                                .unwrap_or(false)
                            {
                                tracing::warn!("overlay layout could not be applied: {error}");
                            }
                        }
                    }
                })
                .detach();
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let region = [desired.card_bounds()];
            let updated = window.update(cx, |_, window, cx| {
                window.resize(desired.window_size());
                window.bounds_changed(cx);
                if desired.interactive {
                    window.set_input_region(Some(&region));
                } else {
                    window.set_input_region(Some(&[]));
                }
            });
            match updated {
                Ok(()) => {
                    tracing::info!(
                        "overlay layout: {:.0}x{:.0} logical, interactive={}",
                        desired.window_width,
                        desired.window_height,
                        desired.interactive
                    );
                }
                Err(error) => {
                    tracing::warn!("overlay layout could not be applied: {error}");
                }
            }
        }
    }

    /// Copy the overlay-mode transcript again (the finished take already
    /// auto-copied it once in the core).
    pub fn overlay_copy_result(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.overlay_result.clone() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            tracing::info!("overlay copy requested the transcript again");
            cx.notify();
        }
    }

    /// Start a new dictation from the overlay's New dictation button or the
    /// collapsed microphone. `Idle` is the normal case; `Error` is accepted
    /// because a failed take has ended and the core allows a fresh start from
    /// it (the error card's buttons must work). A second click before the
    /// core leaves that resting phase is ignored so a double click cannot
    /// start and stop the new take.
    pub fn overlay_start_dictation(&mut self, cx: &mut Context<Self>) {
        if !(self.overlay_actionable()
            || (self.settings.inject == InjectMode::Overlay
                && matches!(self.overlay_mode, OverlayMode::IdleMic)))
            || self.overlay_start_pending
            || !matches!(self.snapshot.phase, Phase::Idle | Phase::Error)
        {
            return;
        }
        self.overlay_start_pending = true;
        self.overlay_start_at = Some(cx.background_executor().now());
        self.core.command(CoreCommand::Toggle);
        tracing::info!("overlay requested a new dictation");
        cx.notify();
    }

    /// The user pressed the left button on the collapsed microphone. Nothing
    /// opens yet: release without moving expands the card, while movement past
    /// [`overlay::OVERLAY_MIC_DRAG_THRESHOLD`] turns the gesture into a drag.
    pub fn overlay_mic_pointer_down(
        &mut self,
        position: Point<Pixels>,
        _window_origin: Point<Pixels>,
        _cx: &mut Context<Self>,
    ) {
        if !self.overlay_mic_target() {
            return;
        }
        self.overlay_mic_press = Some(OverlayMicPress {
            grab: (position.x.as_f32(), position.y.as_f32()),
            moved: false,
        });
    }

    /// Follow the pointer with the collapsed microphone window. The window
    /// origin comes from GPUI's latest window bounds; using it plus the local
    /// grab offset keeps the drag stable even when several moves coalesce
    /// before Windows reports the previous position.
    pub fn overlay_mic_pointer_moved(
        &mut self,
        position: Point<Pixels>,
        window_origin: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut press) = self.overlay_mic_press else {
            return;
        };
        if !self.overlay_mic_target() {
            self.overlay_mic_press = None;
            return;
        }
        let dx = position.x.as_f32() - press.grab.0;
        let dy = position.y.as_f32() - press.grab.1;
        if !press.moved && dx.hypot(dy) < overlay::OVERLAY_MIC_DRAG_THRESHOLD {
            return;
        }
        press.moved = true;
        self.overlay_mic_press = Some(press);
        let layout = self.desired_overlay_layout();
        // Windows reports the measured native anchor. GPUI's window origin can
        // differ from GetWindowRect by the invisible popup resize border, which
        // would make the dropped microphone lag the pointer by that offset.
        // Headless probes and non-Windows backends fall back to window bounds.
        let base = self
            .overlay_native_anchor
            .unwrap_or(overlay::OverlayAnchor {
                x: window_origin.x.as_f32() + layout.window_width / 2.0,
                y: window_origin.y.as_f32() + layout.window_height,
            });
        let anchor = overlay::OverlayAnchor {
            x: base.x + dx,
            y: base.y + dy,
        };
        if self.overlay_anchor != Some(anchor) {
            self.overlay_anchor = Some(anchor);
            self.sync_overlay_layout_deferred(cx);
            cx.notify();
        }
    }

    /// Release the left button on the collapsed microphone: a click expands
    /// the result card again, a completed drag leaves the microphone where it
    /// was dropped. Hover never opens or collapses the card.
    pub fn overlay_mic_pointer_up(&mut self, cx: &mut Context<Self>) {
        let Some(press) = self.overlay_mic_press.take() else {
            return;
        };
        if press.moved {
            cx.notify();
        } else if matches!(self.overlay_mode, OverlayMode::IdleMic) {
            self.overlay_start_dictation(cx);
        } else {
            self.overlay_expand_from_mic(cx);
        }
    }

    /// A release outside the microphone or a new press elsewhere abandons the
    /// gesture without opening anything; any drag distance already applied is
    /// kept so the microphone never snaps back mid-gesture.
    pub fn overlay_mic_pointer_cancel(&mut self, cx: &mut Context<Self>) {
        if self.overlay_mic_press.take().is_some() {
            cx.notify();
        }
    }

    fn overlay_expand_from_mic(&mut self, cx: &mut Context<Self>) {
        if !self.overlay_actionable() || !self.overlay_collapsed {
            return;
        }
        let now = cx.background_executor().now();
        let secs = self.settings.overlay_collapse_secs.max(1);
        self.overlay_collapsed = false;
        self.overlay_collapse_at = Some(now + Duration::from_secs(secs));
        self.overlay_mic_press = None;
        self.sync_overlay_layout_deferred(cx);
        cx.notify();
    }

    /// Apply a layout change requested from a pointer event after that event's
    /// window borrow ends. The headless and Linux paths resize the GPUI window
    /// in place, which cannot be nested inside the window currently dispatching
    /// the click or drag.
    fn sync_overlay_layout_deferred(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |host, cx| {
            let _ = host.update(cx, |host, cx| host.sync_overlay_layout(cx));
        })
        .detach();
    }

    /// The right-hand X on an active card. In overlay mode a dictation that
    /// is still connecting/recording is cancelled without transcription,
    /// copying or history; a local Whisper `Transcribing…` card keeps its
    /// local-only finalisation cancel. The pending guard stops a double click
    /// from queueing the command twice before the phase returns to Idle.
    pub fn overlay_cancel_active(&mut self, cx: &mut Context<Self>) {
        let local_final = self.settings.engine == Engine::Whisper
            && self.snapshot.phase == Phase::Finalising
            && matches!(self.overlay_mode, OverlayMode::Transcribing);
        let overlay_dictation = self.settings.inject == InjectMode::Overlay
            && matches!(self.snapshot.phase, Phase::Connecting | Phase::Recording)
            && matches!(
                self.overlay_mode,
                OverlayMode::Preparing | OverlayMode::Listening
            );
        if self.overlay_cancel_pending || !(local_final || overlay_dictation) {
            return;
        }
        self.overlay_cancel_pending = true;
        self.overlay_mic_press = None;
        if local_final {
            self.core.command(CoreCommand::CancelTranscription);
            tracing::info!("overlay requested cancellation of the local transcription");
        } else {
            self.core.command(CoreCommand::CancelDictation);
            tracing::info!("overlay requested cancellation of the dictation");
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
        // `gpui_kit::open_window` builds the window on a later turn of the
        // foreground loop and its view reads the host: opening from inside
        // `host.update` would double-lease the host. A deferred effect runs
        // after the entity lease is released; the open task is then awaited
        // on the foreground loop and the handle assigned only once the window
        // really exists.
        cx.defer(move |cx| {
            let Some(host) = host.upgrade() else {
                return;
            };
            // The request may have gone stale while it sat in the effect
            // queue: a quit or another open must not be overtaken by a late
            // window creation. Re-check before opening and again before
            // assigning the handle.
            let (quitting, already_open, window_box) = host.read_with(&*cx, |host, _| {
                (
                    host.quitting,
                    host.main_window.is_some(),
                    host.settings.window_box,
                )
            });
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
            let opening = open_main_window(&host, window_box, cx);
            cx.spawn(async move |cx| {
                let opened = opening.await;
                // Re-check after the await: a quit or another open can land
                // while the window creation task is pending.
                host.update(cx, |host, cx| {
                    host.main_open_scheduled = false;
                    match opened {
                        Ok((window, _view)) => {
                            if host.quitting || host.main_window.is_some() {
                                // The host quit (or another request won) while
                                // the window was being built: remove it instead
                                // of leaving a window behind after quit.
                                let _ = window.update(cx, |_, window, _| window.remove_window());
                                tracing::info!("discarding a stale main-window open request");
                            } else {
                                host.main_window = Some(window);
                                tracing::info!("main window opened");
                            }
                        }
                        Err(error) => {
                            if host.quitting {
                                tracing::info!("discarding a stale main-window open request");
                            } else {
                                tracing::error!("could not open the main window: {error}");
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        });
    }

    /// Create the overlay window, respecting the session's policy. A failed
    /// layer-shell creation (Linux) or failed native styling/positioning
    /// (Windows) is recorded and surfaced; no focusable window is substituted.
    pub fn show_overlay(&mut self, cx: &mut Context<Self>) {
        if self.quitting
            || !self.settings.show_popup
            || !self.overlay_mode.is_visible()
            || self.overlay_window.is_some()
            || self.overlay_open_scheduled
        {
            return;
        }
        if let Some(reason) = self.overlay_policy.reason() {
            self.overlay_error = Some(reason.to_string());
            self.overlay_failed_mode = Some(self.overlay_mode.clone());
            tracing::warn!("overlay unavailable: {reason}");
            cx.notify();
            return;
        }
        if overlay::overlay_window_options().is_none() {
            self.overlay_error = Some(OVERLAY_KIND_UNAVAILABLE.into());
            self.overlay_failed_mode = Some(self.overlay_mode.clone());
            cx.notify();
            return;
        }
        self.overlay_open_scheduled = true;
        let host = cx.entity().downgrade();
        // Same reason as the main window: the raw open is scheduled and runs
        // its builder/view outside this host lease.
        cx.defer(move |cx| {
            let Some(host) = host.upgrade() else {
                return;
            };
            // A finish timeout, settings change or quit while this request sat
            // in the effect queue makes it stale: never map an overlay for a
            // host that no longer wants one.
            let (wanted, quitting, active, already_open, _fail_input_region) = host.read_with(
                &*cx,
                |host, _| {
                    (
                        host.overlay_should_show(),
                        host.quitting,
                        host.overlay_mode.is_visible(),
                        host.overlay_window.is_some(),
                        host.overlay_input_region_failure,
                    )
                },
            );
            if !wanted || quitting || !active || already_open {
                host.update(cx, |host, cx| {
                    host.overlay_open_scheduled = false;
                    if !host.quitting && host.overlay_mode.is_visible() {
                        tracing::info!("discarding a stale overlay open request");
                    }
                    cx.notify();
                });
                return;
            }
            let opening = open_overlay_window(&host, cx);
            cx.spawn(async move |cx| {
                let opened = opening.await;
                #[cfg(target_os = "windows")]
                {
                    use crate::overlay_windows;

                    let window = match opened {
                        Ok(window) => window,
                        Err(error) => {
                            host.update(cx, |host, cx| {
                                host.overlay_open_scheduled = false;
                                host.overlay_error = Some(error.to_string());
                                host.overlay_failed_mode = Some(host.overlay_mode.clone());
                                tracing::warn!("overlay unavailable: {error}");
                                cx.notify();
                            });
                            return;
                        }
                    };

                    // Read the current request from the host, then release
                    // its lease. Native Win32 placement and visibility calls
                    // raise synchronous move/resize/visibility notifications;
                    // they must run with no GPUI App borrow held, otherwise
                    // GPUI's callbacks fail with "RefCell already borrowed".
                    let mut wanted = false;
                    let mut quitting = false;
                    let mut active = false;
                    let mut already_open = false;
                    let mut desired = overlay::OverlayLayout::STANDARD;
                    let mut anchor = None;
                    let mut fail_input_region = false;
                    let mut is_test = false;
                    host.update(cx, |host, cx| {
                        wanted = host.overlay_should_show();
                        quitting = host.quitting;
                        active = host.overlay_mode.is_visible();
                        already_open = host.overlay_window.is_some();
                        desired = host.desired_overlay_layout();
                        anchor = host.overlay_anchor;
                        fail_input_region = host.overlay_input_region_failure;
                        is_test = cx.is_test();
                    });
                    if !wanted || quitting || !active || already_open {
                        // Stale by the time the window was built: remove it
                        // outside the host lease so a quit/phase change cannot
                        // leave a mapped window behind.
                        let _ = window.update(cx, |_, window, _| {
                            overlay_windows::hide_overlay_window(window);
                            window.remove_window();
                        });
                        host.update(cx, |host, cx| {
                            host.overlay_open_scheduled = false;
                            if !host.quitting && host.overlay_mode.is_visible() {
                                tracing::info!("discarding a stale overlay open request");
                            }
                            cx.notify();
                        });
                        return;
                    }

                    // Headless probes have no HWND; they only exercise the
                    // simulated input-region failure seam. Production reads
                    // the raw HWND in a short window update and applies the
                    // layered attributes, native styles, size, position and
                    // show while no GPUI App borrow is held.
                    let prepared: anyhow::Result<Option<overlay_windows::OverlayApplied>> = if is_test {
                        if fail_input_region {
                            Err(anyhow::anyhow!(
                                "overlay input region could not be cleared: simulated failure"
                            ))
                        } else {
                            Ok(None)
                        }
                    } else {
                        match window.update(cx, |_, window, _| {
                            overlay_windows::overlay_window_hwnd(window)
                        }) {
                            Ok(Ok(hwnd)) => overlay_windows::apply_overlay_hwnd_layout(
                                hwnd,
                                desired.interactive,
                                desired.window_width,
                                desired.window_height,
                                anchor,
                            )
                            .map(Some),
                            Ok(Err(error)) => Err(error),
                            Err(error) => Err(anyhow::anyhow!(
                                "overlay native window could not be read: {error}"
                            )),
                        }
                    };

                    match prepared {
                        Ok(applied) => {
                            // Publish the handle only after the native window
                            // passed the style/opacity/visibility checks.
                            let mut accepted = false;
                            host.update(cx, |host, cx| {
                                host.overlay_open_scheduled = false;
                                if host.overlay_should_show() && host.overlay_window.is_none() {
                                    host.overlay_window = Some(window);
                                    host.overlay_error = None;
                                    host.overlay_failed_mode = None;
                                    host.overlay_layout_applied = Some(desired);
                                    host.overlay_anchor_applied = anchor;
                                    host.overlay_native_anchor =
                                        applied.map(|applied| applied.logical_anchor());
                                    accepted = true;
                                }
                                cx.notify();
                            });
                            if accepted {
                                if let Some(applied) = applied {
                                    tracing::info!(
                                        "overlay native window ready: topmost, non-activating, layered alpha {}; dpi {}, bottom-centre at ({}, {}) {}x{} physical px{}",
                                        overlay_windows::OVERLAY_LAYERED_ALPHA,
                                        applied.dpi,
                                        applied.placement.x,
                                        applied.placement.y,
                                        applied.placement.width,
                                        applied.placement.height,
                                        if applied.monitor_primary {
                                            " on the primary monitor"
                                        } else {
                                            ""
                                        }
                                    );
                                }
                                tracing::info!(
                                    "overlay shown: Windows topmost tool window (non-activating, layered)"
                                );
                                // A hover/layout change during the native call
                                // may have left a newer request queued.
                                host.update(cx, |host, cx| host.sync_overlay_layout(cx));
                            } else {
                                let _ = window.update(cx, |_, window, _| {
                                    overlay_windows::hide_overlay_window(window);
                                    window.remove_window();
                                });
                                tracing::info!("discarding a stale overlay open request");
                            }
                        }
                        Err(error) => {
                            let _ = window.update(cx, |_, window, _| {
                                overlay_windows::hide_overlay_window(window);
                                window.remove_window();
                            });
                            host.update(cx, |host, cx| {
                                host.overlay_open_scheduled = false;
                                host.overlay_error = Some(error.to_string());
                                host.overlay_failed_mode = Some(host.overlay_mode.clone());
                                tracing::warn!("overlay unavailable: {error}");
                                cx.notify();
                            });
                        }
                    }
                }
                #[cfg(not(target_os = "windows"))]
                {
                    // Revalidate, apply the native overlay setup and assign the
                    // handle in one host update: there is no await between the
                    // stale check and the layer-shell setup, so a request that
                    // went stale while the window was being created can never
                    // flash a mapped layer.
                    host.update(cx, |host, cx| {
                        host.overlay_open_scheduled = false;
                        match opened {
                            Ok(window) => {
                                if !host.overlay_should_show() || host.overlay_window.is_some() {
                                    // Stale by the time the window was built: remove
                                    // it so a quit/phase change cannot leave a mapped
                                    // layer behind.
                                    let _ = window.update(cx, |_, window, _| {
                                        window.remove_window();
                                    });
                                    tracing::info!("discarding a stale overlay open request");
                                } else {
                                    match prepare_overlay_window(window, cx, _fail_input_region) {
                                        Ok(()) => {
                                            host.overlay_window = Some(window);
                                            host.overlay_error = None;
                                            host.overlay_failed_mode = None;
                                            host.overlay_layout_applied = None;
                                            host.overlay_anchor_applied = None;
                                            host.overlay_native_anchor = None;
                                            tracing::info!(
                                                "overlay shown: layer-shell namespace {} (focus false, keyboard interactivity none)",
                                                overlay::OVERLAY_NAMESPACE
                                            );
                                            host.sync_overlay_layout(cx);
                                        }
                                        Err(error) => {
                                            // A failed setup leaves no mapped
                                            // overlay behind: remove the window
                                            // we just created.
                                            let _ = window.update(cx, |_, window, _| {
                                                window.remove_window();
                                            });
                                            host.overlay_error = Some(error.to_string());
                                            host.overlay_failed_mode =
                                                Some(host.overlay_mode.clone());
                                            tracing::warn!("overlay unavailable: {error}");
                                        }
                                    }
                                }
                            }
                            Err(error) => {
                                host.overlay_error = Some(error.to_string());
                                host.overlay_failed_mode = Some(host.overlay_mode.clone());
                                tracing::warn!("overlay unavailable: {error}");
                            }
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        });
    }

    /// Remove the overlay window. Layer-shell options are creation-time on
    /// Linux and the native Windows styles are applied per created HWND, so
    /// the next take opens a fresh window on both platforms.
    pub fn hide_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.overlay_window.take() else {
            return;
        };
        self.overlay_layout_applied = None;
        self.overlay_anchor_applied = None;
        self.overlay_native_anchor = None;
        if window
            .update(cx, |_, window, _| {
                #[cfg(target_os = "windows")]
                crate::overlay_windows::hide_overlay_window(window);
                window.remove_window();
            })
            .is_ok()
        {
            tracing::info!("overlay hidden (window removed)");
        }
        cx.notify();
    }

    /// Close the main window. With `close_to_tray` on (the default) the
    /// process, tray and core stay alive; with it off the close takes the
    /// explicit quit path. The final box is sampled before the window goes.
    pub fn close_main(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.main_window.take() else {
            return;
        };
        if let Ok(Some(boxed)) =
            window.update(cx, |_, window, _| window_box_of(window.window_bounds()))
        {
            self.record_window_box(boxed, cx);
        }
        if window
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
            && self.settings.close_to_tray
        {
            tracing::info!("main window closed; staying alive under QuitMode::Explicit");
        }
        if !self.settings.close_to_tray {
            tracing::info!("close-to-tray is off; closing the main window quits");
            self.quit(cx);
            return;
        }
        cx.notify();
    }

    /// Queue the normal close-to-tray path for the main window. UI event
    /// handlers must use this instead of calling [`Self::close_main`]
    /// synchronously: GPUI takes the window out of its map while dispatching
    /// that window's input, so a nested `window.update` from the click handler
    /// returns `Err` and the window stays open. The pump runs it on the next
    /// tick, outside the window update. The titlebar X and compositor close
    /// requests both end up here.
    pub fn request_close(&self) {
        let _ = self.events_tx.send(HostEvent::CloseMain);
    }

    fn window_closed(&mut self, window_id: WindowId, cx: &mut Context<Self>) {
        if self
            .main_window
            .is_some_and(|window| window.window_id() == window_id)
        {
            self.main_window = None;
            if self.settings.close_to_tray {
                tracing::info!("main window closed; keeping the process, tray and core alive");
            } else {
                tracing::info!("close-to-tray is off; closing the main window quits");
                self.quit(cx);
                return;
            }
        }
        if self
            .overlay_window
            .is_some_and(|window| window.window_id() == window_id)
        {
            self.overlay_window = None;
            self.overlay_layout_applied = None;
            self.overlay_anchor_applied = None;
            self.overlay_native_anchor = None;
            tracing::info!("overlay window closed");
            // If the overlay still has something to show, recreate it;
            // otherwise it stays closed until the next state.
            if self.overlay_should_show() {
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
        #[cfg(windows)]
        if let Some(mut hotkey) = self.hotkey.take() {
            hotkey.stop();
            self.hotkey_shortcut = None;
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

    /// The latest real 0..1 voice level.
    pub fn level(&self) -> f32 {
        self.level
    }

    /// The thirteen band heights the overlay is currently drawing (animated
    /// toward the latest real frame unless `reduce_motion` is on).
    pub fn displayed_bands(&self) -> [f32; BANDS] {
        self.displayed_bands
    }

    /// The current overlay state language.
    pub fn overlay_mode(&self) -> &OverlayMode {
        &self.overlay_mode
    }

    pub fn overlay_until(&self) -> Option<Instant> {
        self.overlay_until
    }

    /// The overlay-mode transcript shown on the interactive result card.
    pub fn overlay_result_text(&self) -> Option<&str> {
        self.overlay_result.as_deref()
    }

    /// Whether the finished overlay-mode card is collapsed to the microphone.
    pub fn overlay_collapsed(&self) -> bool {
        self.overlay_collapsed
    }

    pub fn overlay_collapse_at(&self) -> Option<Instant> {
        self.overlay_collapse_at
    }

    /// The moved bottom-centre anchor, or `None` for the default position.
    pub fn overlay_anchor(&self) -> Option<overlay::OverlayAnchor> {
        self.overlay_anchor
    }

    /// Whether the local-transcription cancel click is waiting for the core
    /// to leave Finalising.
    pub fn overlay_cancel_pending(&self) -> bool {
        self.overlay_cancel_pending
    }

    pub fn overlay_is_actionable(&self) -> bool {
        self.overlay_actionable()
    }

    /// Whether the overlay watchdog has hidden an overdue active card.
    pub fn overlay_watchdog_tripped(&self) -> bool {
        self.overlay_stale
    }

    pub fn retry_available(&self) -> bool {
        self.snapshot.retry_available
    }

    pub fn held_players(&self) -> &[HeldPlayer] {
        &self.snapshot.held_players
    }

    pub fn last_outcome(&self) -> Option<InsertOutcome> {
        self.snapshot.last_outcome
    }

    pub fn section(&self) -> MainSection {
        self.section
    }

    pub fn license_open(&self) -> bool {
        self.license_open
    }

    /// The live settings the tray/window apply (updated from the core's
    /// initial snapshot, door settings events and UI writes).
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn settings_snapshot(&self) -> Option<&SettingsSnapshot> {
        self.settings_snapshot.as_ref()
    }

    /// The core's note for the last accepted UI settings write.
    pub fn settings_notice(&self) -> Option<&str> {
        self.settings_notice.as_deref()
    }

    /// The core's error for the last rejected UI settings write (the running
    /// settings and file are unchanged).
    pub fn settings_error(&self) -> Option<&str> {
        self.settings_error.as_deref()
    }

    pub fn environment(&self) -> Option<&HostEnvironment> {
        self.environment.as_ref()
    }

    /// The shared T25 history handle, if the backend exposes it.
    pub fn history(&self) -> Option<Arc<Mutex<History>>> {
        self.core.history()
    }

    /// Queue a settings change for T30/Settings; the result arrives through
    /// the pump as [`CoreUpdate::SettingsApplied`] and updates the host cache.
    pub fn apply_settings(&mut self, changes: BTreeMap<String, String>) {
        self.core.set_settings(changes);
    }

    /// Open the main window at a section (the tray and T32 onboarding hook).
    pub fn open_section(&mut self, section: MainSection, cx: &mut Context<Self>) {
        self.set_section(section, cx);
        self.open_or_raise_main(cx);
    }

    /// Replace the panel operations used by Settings/Onboarding. Production
    /// calls this with [`crate::panel::ProductionServices`] before `start`;
    /// existing headless probes keep the safe no-op default.
    pub fn set_panel_services(&mut self, services: Arc<dyn PanelServices>) {
        self.panel_services = services;
    }

    pub fn panel_services(&self) -> Arc<dyn PanelServices> {
        Arc::clone(&self.panel_services)
    }

    /// `Some(true/false)` when the host has a data folder and a completion
    /// marker; `None` for environment-free probes.
    pub fn onboarding_complete(&self) -> Option<bool> {
        self.onboarding_complete
    }

    /// True for a fresh HOME whose guided first run has not been completed.
    pub fn onboarding_pending(&self) -> bool {
        self.onboarding_complete == Some(false)
    }

    /// Open the onboarding flow from Settings (works for completed users who
    /// want to review setup again).
    pub fn open_onboarding(&mut self, cx: &mut Context<Self>) {
        self.section = MainSection::Onboarding;
        self.license_open = false;
        cx.notify();
    }

    /// Mark the guided first run complete (idempotent) and open History.
    /// Dismissing/skipping never calls this: an incomplete setup stays honest.
    pub fn finish_onboarding(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(environment) = &self.environment else {
            return Err("the app data folder is unavailable in this host".to_string());
        };
        onboarding::mark_complete(&environment.paths)
            .map_err(|error| format!("could not record onboarding completion: {error}"))?;
        self.onboarding_complete = Some(true);
        self.section = MainSection::History;
        self.license_open = false;
        cx.notify();
        Ok(())
    }

    /// Leave the onboarding flow without marking it complete. History keeps a
    /// visible route back into setup for an incomplete first run.
    pub fn skip_onboarding(&mut self, cx: &mut Context<Self>) {
        self.section = MainSection::History;
        self.license_open = false;
        cx.notify();
    }

    /// Number of stored history entries, when the backend exposes history.
    pub fn history_count(&self) -> Option<usize> {
        self.core.history().map(|history| {
            history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
        })
    }

    /// The core backend behind the host, so T25/T30 background jobs can call
    /// its blocking history clear/paste operations off the GPUI thread.
    pub fn core_backend(&self) -> Arc<dyn CoreBackend> {
        Arc::clone(&self.core)
    }

    /// Count (`confirm = false`) or clear (`confirm = true`) history through
    /// the core's serialized history/door path. Returns the exact count before
    /// clearing. Blocking: callers must run this off the GPUI foreground thread
    /// (the T30 History clear link and T25's view share this seam).
    pub fn history_clear(&self, confirm: bool) -> Result<usize, String> {
        let count = if confirm {
            self.core
                .history()
                .map(|history| {
                    history
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .len()
                })
                .unwrap_or(0)
        } else {
            0
        };
        let result = self.core.history_clear(confirm)?;
        if confirm {
            Ok(if result > 0 { result } else { count })
        } else {
            Ok(result)
        }
    }

    /// Re-paste the newest (or selected) history entry through the core's
    /// target-verified paste helper. Blocking; callers must run it off the
    /// foreground thread. Returns the safe outcome and note.
    pub fn paste_last_history(&self, id: Option<&str>) -> Result<HistoryPasteReply, String> {
        self.core.paste_last(id)
    }

    /// Hide the main window for a history re-paste without taking the
    /// close-to-tray quit path. The window-closed callback later sees no main
    /// handle and ignores it, so the host and tray stay alive even when
    /// `close_to_tray` is off.
    fn hide_main_for_paste(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.main_window.take() else {
            return;
        };
        if let Ok(Some(boxed)) =
            window.update(cx, |_, window, _| window_box_of(window.window_bounds()))
        {
            self.record_window_box(boxed, cx);
        }
        if window
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
        {
            tracing::info!("main window hidden for a history paste");
        }
        cx.notify();
    }

    /// Begin a T25 history re-paste: hide the window, wait for the external
    /// target to settle, then ask the core (off the UI thread) to confirm the
    /// target and insert at most once. Returns false when a paste is already
    /// in flight.
    pub fn paste_history(&mut self, id: Option<String>, cx: &mut Context<Self>) -> bool {
        if self.quitting || self.paste_in_flight {
            return false;
        }
        self.paste_in_flight = true;
        self.paste_id = id;
        self.paste_ready_at = Some(cx.background_executor().now() + PASTE_HIDE_SETTLE);
        self.paste_slot = None;
        self.paste_outcome = None;
        self.paste_notice = None;
        self.paste_error = None;
        self.hide_main_for_paste(cx);
        cx.notify();
        true
    }

    /// Advance the T25 paste timer/worker on the pump. Returns whether the
    /// visible history state changed.
    fn advance_history_paste(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        if !self.paste_in_flight {
            return false;
        }
        if let Some(slot) = self.paste_slot.take() {
            let result = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            match result {
                Some(result) => return self.finish_history_paste(result, cx),
                None => {
                    self.paste_slot = Some(slot);
                    return false;
                }
            }
        }
        if self.paste_ready_at.is_some_and(|ready| now >= ready) {
            self.paste_ready_at = None;
            let core = Arc::clone(&self.core);
            let id = self.paste_id.clone();
            let slot: PasteSlot = Arc::new(Mutex::new(None));
            let worker_slot = Arc::clone(&slot);
            cx.background_executor()
                .spawn(async move {
                    let result = core.paste_last(id.as_deref());
                    *worker_slot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                })
                .detach();
            self.paste_slot = Some(slot);
        }
        false
    }

    fn finish_history_paste(
        &mut self,
        result: Result<HistoryPasteReply, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.paste_in_flight = false;
        self.paste_slot = None;
        self.paste_id = None;
        self.paste_ready_at = None;
        match result {
            Ok(reply) => {
                let outcome = reply.outcome;
                let default_note = match outcome.as_str() {
                    "committed" => "Pasted the history entry.",
                    "copied" => "Copied to clipboard instead.",
                    _ => "History paste completed.",
                };
                let note = reply
                    .note
                    .filter(|note| !note.trim().is_empty())
                    .unwrap_or_else(|| default_note.to_string());
                tracing::info!("history paste finished: {outcome}");
                self.paste_outcome = Some(outcome.clone());
                self.paste_notice = Some(note);
                self.paste_error = None;
                if outcome != "committed" {
                    // A copy fallback (or an unexpected outcome) needs the UI
                    // back so the owner sees the safe message; a committed
                    // insert leaves the external target focused.
                    self.open_or_raise_main(cx);
                }
            }
            Err(error) => {
                self.paste_outcome = None;
                self.paste_notice = None;
                self.paste_error = Some(error);
                self.open_or_raise_main(cx);
            }
        }
        cx.notify();
        true
    }

    pub fn paste_in_flight(&self) -> bool {
        self.paste_in_flight
    }

    pub fn paste_outcome(&self) -> Option<&str> {
        self.paste_outcome.as_deref()
    }

    pub fn last_paste_notice(&self) -> Option<&str> {
        self.paste_notice.as_deref()
    }

    pub fn last_paste_error(&self) -> Option<&str> {
        self.paste_error.as_deref()
    }

    pub fn set_section(&mut self, section: MainSection, cx: &mut Context<Self>) {
        self.section = section;
        if section != MainSection::About {
            self.license_open = false;
        }
        cx.notify();
    }

    pub fn open_license(&mut self, cx: &mut Context<Self>) {
        self.section = MainSection::About;
        self.license_open = true;
        cx.notify();
    }

    pub fn close_license(&mut self, cx: &mut Context<Self>) {
        self.license_open = false;
        cx.notify();
    }

    /// Queue the T26 retry-last action (the tray row uses the same seam).
    pub fn retry_last(&self) -> bool {
        self.core.retry_last()
    }

    /// Queue the T27 media-resume action.
    pub fn resume_media(&self) -> bool {
        self.core.resume_media()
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

    /// A one-line summary of the overlay's state for probes and surface text.
    pub fn overlay_status_label(&self) -> String {
        if self.overlay_window.is_some() {
            return "shown (layer-shell, non-focusing)".into();
        }
        if !self.settings.show_popup {
            return "hidden (show popup off)".into();
        }
        if let OverlayPolicy::Disabled(reason) = &self.overlay_policy {
            return format!("disabled: {reason}");
        }
        if let Some(error) = &self.overlay_error {
            return format!("unavailable: {error}");
        }
        "hidden (ready for layer-shell)".into()
    }

    fn handle_settings_applied(&mut self, result: SettingsApplyResult, cx: &mut Context<Self>) {
        if result.ok {
            self.settings_error = None;
            self.settings_notice = result.note.clone();
            if let Some(snapshot) = result.snapshot {
                self.apply_settings_snapshot(snapshot, cx);
            }
        } else {
            self.settings_error = result.error.clone();
            self.settings_notice = result.note.clone();
            tracing::warn!(
                "settings change was rejected: {}",
                self.settings_error.as_deref().unwrap_or("no reason given")
            );
        }
        cx.notify();
    }

    fn apply_settings_snapshot(&mut self, snapshot: SettingsSnapshot, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        let first = self.settings_snapshot.is_none();
        let previous = self.settings.clone();
        self.settings = snapshot.settings.clone();
        self.settings_snapshot = Some(snapshot);
        self.overlay_failed_mode = None;
        #[cfg(windows)]
        self.sync_hotkey();
        #[cfg(target_os = "linux")]
        if first || previous.shortcut != self.settings.shortcut {
            self.sync_hyprland_snippet();
        }
        // The autostart entry follows `start_at_login` live (first run with
        // the default true creates it; turning it off removes it).
        self.reconcile_autostart();
        if previous.show_popup != self.settings.show_popup
            || previous.reduce_motion != self.settings.reduce_motion
        {
            if !self.settings.show_popup {
                self.hide_overlay(cx);
            } else if self.overlay_mode.is_visible() {
                self.sync_overlay(cx);
            }
            if self.settings.reduce_motion {
                self.displayed_bands = self.target_bands;
            }
            cx.notify();
        }
        if previous.inject != self.settings.inject
            && self.settings.inject != InjectMode::Overlay
            && (self.overlay_mode.is_overlay_actionable()
                || matches!(self.overlay_mode, OverlayMode::IdleMic))
        {
            // Leaving overlay mode dismisses the persistent overlay result /
            // error / no-speech card and the standby microphone; the next take
            // uses the new mode.
            self.overlay_mode = OverlayMode::Hidden;
            self.overlay_until = None;
            self.overlay_result = None;
            self.overlay_collapsed = false;
            self.overlay_collapse_at = None;
            self.overlay_mic_press = None;
            self.overlay_start_pending = false;
            self.overlay_start_at = None;
            self.hide_overlay(cx);
        }
        if self.settings.inject == InjectMode::Overlay
            && matches!(self.overlay_mode, OverlayMode::Hidden)
            && matches!(self.snapshot.phase, Phase::Idle | Phase::Error)
        {
            // Selecting overlay injection shows the microphone immediately,
            // including the first settings snapshot at app startup.
            self.enter_idle_mic();
        }
        if previous.overlay_collapse_secs != self.settings.overlay_collapse_secs
            && self.overlay_collapse_at.is_some()
        {
            let secs = self.settings.overlay_collapse_secs.max(1);
            self.overlay_collapse_at =
                Some(cx.background_executor().now() + Duration::from_secs(secs));
        }
        self.sync_overlay(cx);
        self.sync_overlay_layout(cx);
        cx.notify();
    }

    /// The production Windows `RegisterHotKey` registration follows the idle
    /// `shortcut` setting. A no-op in headless probes because
    /// `enable_system_hotkey` was never called.
    #[cfg(windows)]
    fn sync_hotkey(&mut self) {
        if !self.hotkey_enabled || self.quitting {
            return;
        }
        let shortcut = shortcut::parse_or_default(&self.settings.shortcut);
        if hotkey_registration_current(self.hotkey.is_some(), self.hotkey_shortcut, shortcut) {
            return;
        }
        if let Some(mut hotkey) = self.hotkey.take() {
            hotkey.stop();
        }
        self.hotkey_shortcut = None;
        self.shortcut_error = None;
        let events = self.events_tx.clone();
        let config = HotkeyConfig::default().with_shortcut(shortcut);
        match GlobalHotkey::start(config, move |signal| {
            let event = match signal {
                HotkeySignal::Toggle => HostEvent::Toggle,
            };
            let _ = events.send(event);
        }) {
            Ok(hotkey) => {
                self.hotkey = Some(hotkey);
                self.hotkey_shortcut = Some(shortcut);
                tracing::info!(
                    shortcut = shortcut.as_str(),
                    "global dictation hotkey registered"
                );
            }
            Err(error) => {
                self.hotkey_shortcut = None;
                self.shortcut_error = Some(error.to_string());
                tracing::warn!(
                    shortcut = shortcut.as_str(),
                    "global dictation hotkey unavailable: {error}"
                );
            }
        }
    }

    /// Keep the app's own generated Hyprland snippet in step with the selected
    /// shortcut. This never touches the owner's config and never reloads
    /// Hyprland; the Settings copy tells the owner to reload. A default
    /// shortcut does not create a snippet that was never generated.
    #[cfg(target_os = "linux")]
    fn sync_hyprland_snippet(&self) {
        let Some(environment) = self.environment.as_ref() else {
            return;
        };
        let shortcut = shortcut::parse_or_default(&self.settings.shortcut);
        if shortcut.is_right_alt() && !environment.paths.hyprland_snippet_file.exists() {
            return;
        }
        match snippet::write_with_shortcut(
            &environment.paths,
            &snippet::installed_cli_path(),
            &shortcut,
        ) {
            Ok(outcome) => tracing::info!("Hyprland snippet: {outcome:?}"),
            Err(error) => tracing::warn!("could not regenerate the Hyprland snippet: {error}"),
        }
    }

    fn reconcile_autostart(&self) {
        #[cfg(windows)]
        if !self.autostart_enabled {
            return;
        }
        let Some(environment) = &self.environment else {
            return;
        };
        match autostart::reconcile(
            self.settings.start_at_login,
            &environment.executable,
            &environment.env,
        ) {
            Ok(outcome) => tracing::debug!("autostart: {outcome:?}"),
            Err(error) => tracing::warn!("autostart could not be updated: {error}"),
        }
    }

    /// Opt this host into the real per-user autostart registration on Windows.
    /// Production `main` calls this once before `start`; headless probes never
    /// do, so they cannot mutate the owner's HKCU Run key. Linux is unchanged.
    #[cfg(windows)]
    pub fn enable_system_autostart(&mut self, enabled: bool) {
        self.autostart_enabled = enabled;
    }

    /// Opt this host into the production Windows `RegisterHotKey`
    /// registration. Headless probes never call it, so they cannot register a
    /// real global hot key.
    #[cfg(windows)]
    pub fn enable_system_hotkey(&mut self, enabled: bool) {
        self.hotkey_enabled = enabled;
    }

    /// A readable sentence when Windows refused the selected shortcut. `None`
    /// until the production hook tries to register; always `None` on Linux
    /// (there the snippet note explains the Hyprland reload instead).
    pub fn shortcut_error(&self) -> Option<&str> {
        self.shortcut_error.as_deref()
    }

    fn current_history_signature(&self) -> Option<(usize, Option<String>)> {
        let history = self.core.history()?;
        let history = history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some((
            history.len(),
            history.entries().last().map(|entry| entry.id.clone()),
        ))
    }

    /// Detect external history mutations on the pump (CLI/controller writes
    /// share the History document with the view). Returns whether it changed.
    fn track_history(&mut self) -> bool {
        let signature = self.current_history_signature();
        if signature == self.history_signature {
            return false;
        }
        self.history_signature = signature;
        true
    }

    /// Sample the main window's box on the pump and persist it only when it
    /// moved. Returns whether the settings cache changed.
    fn track_window_box(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(window) = self.main_window else {
            return false;
        };
        let Ok(Some(boxed)) =
            window.update(cx, |_, window, _| window_box_of(window.window_bounds()))
        else {
            return false;
        };
        if self.settings.window_box == Some(boxed) || self.window_box_attempt == Some(boxed) {
            return false;
        }
        self.record_window_box(boxed, cx)
    }

    /// Persist the sampled main-window box through the core's preserving
    /// settings path and refresh the host cache from the returned snapshot, so
    /// a concurrent CLI settings change is never overwritten with stale data.
    fn record_window_box(&mut self, boxed: WindowBox, cx: &mut Context<Self>) -> bool {
        if self.settings.window_box == Some(boxed) || self.window_box_attempt == Some(boxed) {
            return false;
        }
        self.window_box_attempt = Some(boxed);
        match self.core.set_window_box(Some(boxed)) {
            Ok(snapshot) => {
                self.apply_settings_snapshot(snapshot, cx);
                true
            }
            Err(error) => {
                tracing::warn!("could not persist the window box: {error}");
                false
            }
        }
    }
}

/// Whether the production hot-key registration already satisfies `wanted`.
/// A previous attempt that failed leaves no running registration, so saving
/// the same shortcut again (or resetting to the default) must retry instead
/// of returning early on a stale recorded shortcut.
#[cfg(windows)]
fn hotkey_registration_current(
    running: bool,
    registered: Option<Shortcut>,
    wanted: Shortcut,
) -> bool {
    running && registered == Some(wanted)
}

/// Open the main window outside any `Host` lease. `gpui_kit::open_window`
/// builds the window on a later turn of the foreground loop and the view reads
/// the host, so the caller must not be inside `host.update`; the returned task
/// resolves once the window exists.
fn open_main_window(
    host: &Entity<Host>,
    window_box: Option<WindowBox>,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<MainWindow>)>> {
    let bounds = launch_bounds(window_box, cx);
    let mut options = main_window_options();
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    let close_events = host.read(cx).events_tx.clone();
    let view_host = host.clone();
    gpui_kit::open_window(options, cx, move |window, cx| {
        // Route platform close requests (compositor action, decoration X or a
        // window-manager shortcut) through the host pump, so they follow the
        // same close-to-tray / explicit-quit decision as the in-app X button.
        // Returning false keeps the platform from destroying the surface
        // before the host has applied the setting.
        let close_events = close_events.clone();
        window.on_window_should_close(cx, move |_window, _cx| {
            close_events.send(HostEvent::CloseMain).is_err()
        });
        let view_host = view_host.clone();
        cx.new(move |cx| MainWindow::new(view_host, window, cx))
    })
}

#[cfg(target_os = "windows")]
const OVERLAY_KIND_UNAVAILABLE: &str = "topmost overlay window kind unavailable";
#[cfg(not(target_os = "windows"))]
const OVERLAY_KIND_UNAVAILABLE: &str = "layer-shell window kind unavailable";

/// Open the overlay outside any `Host` lease. The returned task resolves once
/// the raw window exists; the host then revalidates the request and calls
/// [`prepare_overlay_window`] to make it input-transparent.
///
/// On Wayland that means a layer-shell surface with its input region cleared;
/// a missing layer-shell protocol, a failed creation or a failed input-region
/// clear is an error, and a newly created window is removed instead of leaving
/// a mapped layer with the default full input region (which could swallow
/// pointer input). On Windows the layer-shell protocol does not exist:
/// `window.set_input_region` is a no-op there, so the exact HWND of the GPUI
/// window is restyled and positioned by [`crate::overlay_windows`] as a
/// topmost, non-activating, click-through tool window; the window is created
/// hidden and only shown after that styling succeeds. The adapter hides the
/// native window on any failure and the caller then removes the GPUI window,
/// so no focusable fallback window is ever left mapped. Deliberately raw
/// `cx.open_window`, not `gpui_kit::open_window`: the kit opener wraps the
/// view in `base::Root`, whose component `WindowState` plugin paints a
/// full-window background and border. On a layer surface that shows as an
/// opaque rectangular plate around the rounded card (owner UI review,
/// 2026-12-16).
fn open_overlay_window(host: &Entity<Host>, cx: &mut App) -> Task<anyhow::Result<AnyWindowHandle>> {
    let Some(options) = overlay::overlay_window_options() else {
        return Task::ready(Err(anyhow::anyhow!(OVERLAY_KIND_UNAVAILABLE)));
    };
    let view_host = host.clone();
    let opening = cx.open_window(options, move |_window, cx| {
        let view_host = view_host.clone();
        cx.new(move |cx| OverlayView::new(view_host, cx))
    });
    cx.spawn(async move |_| {
        let window: AnyWindowHandle = opening.await?.into();
        let result: anyhow::Result<AnyWindowHandle> = Ok(window);
        result
    })
}

/// Make a freshly created overlay input-transparent. Runs immediately after
/// the raw open task resolves, before any further await, so the stale check
/// and this setup share one host update.
///
/// * Wayland/Linux: clear the layer surface's input region so pointer input
///   passes through the whole surface, not just the transparent pixels. A
///   failure is returned; the caller removes the window instead of leaving a
///   layer with the default full input region mapped.
/// * Windows: apply and validate the native overlay contract through the
///   exact HWND. `overlay_window_options` creates the window with `show:
///   false`, so the window stays hidden while GPUI builds and draws its first
///   frame; this adapter's `SetWindowPos(.. SWP_SHOWWINDOW)` +
///   `ShowWindow(SW_SHOWNOACTIVATE)` is the step that shows it, after the
///   topmost/non-activating/click-through styles and bottom-centre placement
///   are in place. Any failure hides the native window before returning, and
///   the caller removes the GPUI window. GPUI's deterministic test backend has
///   no HWND; production windows always expose one, and the simulated-failure
///   seam still fails under the test backend so probes keep exercising
///   cleanup.
#[cfg(not(target_os = "windows"))]
fn prepare_overlay_window(
    window: AnyWindowHandle,
    cx: &mut Context<Host>,
    simulate_input_region_failure: bool,
) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    {
        if simulate_input_region_failure {
            return Err(anyhow::anyhow!(
                "overlay input region could not be cleared: simulated failure"
            ));
        }
        if cx.is_test() {
            return Ok(());
        }
        match window.update(cx, |_, window, _| {
            crate::overlay_windows::apply_overlay_window(window)
        }) {
            Ok(Ok(applied)) => {
                let placement = applied.placement;
                tracing::info!(
                    "overlay native window ready: topmost, non-activating, click-through; dpi {}, bottom-centre at ({}, {}) {}x{} physical px{}",
                    applied.dpi,
                    placement.x,
                    placement.y,
                    placement.width,
                    placement.height,
                    if applied.monitor_primary {
                        " on the primary monitor"
                    } else {
                        ""
                    }
                );
                Ok(())
            }
            Ok(Err(error)) => Err(error),
            Err(error) => Err(anyhow::anyhow!(
                "overlay native window could not be updated: {error}"
            )),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let empty: &[gpui::Bounds<gpui::Pixels>] = &[];
        if simulate_input_region_failure {
            return Err(anyhow::anyhow!(
                "overlay input region could not be cleared: simulated failure"
            ));
        }
        window
            .update(cx, |_, window, _| window.set_input_region(Some(empty)))
            .map_err(|error| anyhow::anyhow!("overlay input region could not be cleared: {error}"))
    }
}

/// The main window's options, so the headless probes can assert the identity
/// the desktop entry matches.
pub fn main_window_options() -> WindowOptions {
    WindowOptions {
        app_id: Some("warp-scribe".into()),
        window_min_size: Some(size(px(MIN_WINDOW_W), px(MIN_WINDOW_H))),
        titlebar: Some(TitlebarOptions {
            title: Some("Warp Scribe".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The remembered box as settings store it: the windowed restore box even
/// while maximized/fullscreen, then the suite's `WindowBox::sane` clamp.
fn window_box_of(bounds: WindowBounds) -> Option<WindowBox> {
    let bounds = match bounds {
        WindowBounds::Windowed(bounds)
        | WindowBounds::Maximized(bounds)
        | WindowBounds::Fullscreen(bounds) => bounds,
    };
    WindowBox {
        x: bounds.origin.x.to_i32(),
        y: bounds.origin.y.to_i32(),
        w: bounds.size.width.to_i32(),
        h: bounds.size.height.to_i32(),
    }
    .sane()
}

/// The suite's window-box launch rule: a stored box opens only when it still
/// overlaps a display; a missing, broken or off-screen box opens centred at
/// the 1500×960 family design size.
fn launch_bounds(window_box: Option<WindowBox>, cx: &App) -> Bounds<gpui::Pixels> {
    window_box
        .and_then(WindowBox::sane)
        .map(|boxed| {
            Bounds::new(
                point(px(boxed.x as f32), px(boxed.y as f32)),
                size(px(boxed.w as f32), px(boxed.h as f32)),
            )
        })
        .filter(|bounds| {
            cx.displays()
                .iter()
                .any(|display| bounds_overlap(display.visible_bounds(), *bounds))
        })
        .unwrap_or_else(|| {
            Bounds::centered(None, size(px(DEFAULT_WINDOW_W), px(DEFAULT_WINDOW_H)), cx)
        })
}

fn bounds_overlap(first: Bounds<gpui::Pixels>, second: Bounds<gpui::Pixels>) -> bool {
    let x_overlap = (first.origin.x + first.size.width).min(second.origin.x + second.size.width)
        - first.origin.x.max(second.origin.x);
    let y_overlap = (first.origin.y + first.size.height).min(second.origin.y + second.size.height)
        - first.origin.y.max(second.origin.y);
    x_overlap > px(0.) && y_overlap > px(0.)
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

    #[cfg(windows)]
    #[test]
    fn a_failed_hotkey_registration_is_not_mistaken_for_a_running_one() {
        use warp_scribe_core::shortcut::Shortcut;

        let wanted = Shortcut::parse("ctrl+shift+space").unwrap();
        assert!(hotkey_registration_current(true, Some(wanted), wanted));
        assert!(
            !hotkey_registration_current(false, Some(wanted), wanted),
            "a failed start leaves no registration, so the same shortcut must be retried"
        );
        assert!(!hotkey_registration_current(false, None, wanted));
        assert!(!hotkey_registration_current(true, None, wanted));
        assert!(!hotkey_registration_current(
            true,
            Some(Shortcut::parse("f9").unwrap()),
            wanted
        ));
    }

    #[test]
    fn the_main_window_identity_matches_the_desktop_entry() {
        let options = main_window_options();
        assert_eq!(options.app_id.as_deref(), Some("warp-scribe"));
        assert_eq!(options.window_min_size, Some(size(px(640.), px(480.))));
        let titlebar = options.titlebar.expect("a normal window has a titlebar");
        assert_eq!(titlebar.title.as_deref(), Some("Warp Scribe"));
    }

    #[test]
    fn capture_hooks_select_the_expected_section() {
        assert_eq!(MainSection::from_capture_hook(None), MainSection::History);
        assert_eq!(
            MainSection::from_capture_hook(Some("settings")),
            MainSection::Settings
        );
        assert_eq!(
            MainSection::from_capture_hook(Some(" About ")),
            MainSection::About
        );
        assert_eq!(
            MainSection::from_capture_hook(Some("history")),
            MainSection::History
        );
        assert_eq!(
            MainSection::from_capture_hook(Some("unknown")),
            MainSection::History
        );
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
