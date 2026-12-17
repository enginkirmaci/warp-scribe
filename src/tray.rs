//! The production tray.
//!
//! On Linux this is the StatusNotifier tray (T23): it runs on its own thread
//! with a current-thread Tokio runtime, the GPUI thread never touches D-Bus,
//! and menu/activation callbacks only send a [`HostEvent`] down a plain
//! channel. State updates from the UI are queued on an unbounded channel and
//! applied on the tray thread. The host pump polls the channel on a timer
//! (this GPUI rev does not wake foreground tasks from other threads), so tray
//! updates never block the UI thread.
//!
//! On Windows the public [`TrayLink`], [`TrayPhase`] and [`TrayState`] names
//! are the same, but the backend is the native notification-area icon and
//! popup menu in [`crate::tray_windows`]. The platform-neutral phase/state
//! model and the live palette tint mapping stay here so both backends draw
//! the same T08 glyphs in the same colours.
//!
//! T23 owns the full tray: phase icons rasterized from the T08 brand assets,
//! the complete menu (Start/Stop, History, Settings, status, Retry failed
//! take, Resume media, Quit) with enablement by phase/state, the bounded
//! plain-text tooltip (never window titles or keys), left-click open, and
//! recovery when the StatusNotifier host disappears (ksni retries; the tray
//! thread reports offline/online without crashing).

use std::time::Duration;

use gpui::Rgba;
use warp_scribe_core::session::Phase as CorePhase;
use warpui_kit_core::palette;

#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::mpsc::Sender;
#[cfg(target_os = "linux")]
use std::thread::{self, JoinHandle};

#[cfg(target_os = "linux")]
use ksni::menu::StandardItem;
#[cfg(target_os = "linux")]
use ksni::{Category, Icon, MenuItem, OfflineReason, Status, ToolTip, Tray, TrayMethods};

#[cfg(target_os = "linux")]
use crate::host::HostEvent;
#[cfg(target_os = "linux")]
use crate::tray_icon;

/// The largest plain-text detail the tooltip carries, in characters.
pub const DETAIL_MAX_CHARS: usize = 160;

/// The ksni tray's icon size. `ksni::Icon` carries ARGB32 pixels.
pub const TRAY_ICON_SIZE: usize = 32;

/// How long explicit quit waits for the tray teardown before leaving the
/// already-signalled thread for process exit. Shared by both platform backends.
pub(crate) const SHUTDOWN_WAIT: Duration = Duration::from_millis(800);

/// The four tray phases: idle, recording (preparing/recording), transcribing
/// (finalising) and error.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TrayPhase {
    #[default]
    Idle,
    Recording,
    Transcribing,
    Error,
}

impl TrayPhase {
    /// The word the tooltip and menu show for this phase.
    pub fn label(self) -> &'static str {
        match self {
            TrayPhase::Idle => "Idle",
            TrayPhase::Recording => "Recording",
            TrayPhase::Transcribing => "Transcribing",
            TrayPhase::Error => "Error",
        }
    }

    /// Map the core session phase onto the tray's four phases. `Connecting`
    /// is shown as recording because the microphone is being prepared for the
    /// same take; T23 may split it into a preparing icon.
    pub fn from_core(phase: CorePhase) -> Self {
        match phase {
            CorePhase::Idle => TrayPhase::Idle,
            CorePhase::Connecting | CorePhase::Recording => TrayPhase::Recording,
            CorePhase::Finalising => TrayPhase::Transcribing,
            CorePhase::Error => TrayPhase::Error,
        }
    }
}

/// What the tray shows: the phase and the bounded plain-text detail (the last
/// transcript, else the last error). The host builds this from the core
/// snapshot on its pump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayState {
    pub phase: TrayPhase,
    pub detail: String,
    /// T26: a finalised failed take is available for retry.
    pub retry_available: bool,
    /// T27: identities of players currently held by the media pause ticket.
    pub held_players: Vec<String>,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            phase: TrayPhase::Idle,
            detail: "No transcript yet".into(),
            retry_available: false,
            held_players: Vec::new(),
        }
    }
}

impl TrayState {
    /// Build the tray state from a core snapshot's phase and bounded detail.
    pub fn from_snapshot(snapshot: &crate::core_host::CoreSnapshot) -> Self {
        Self {
            phase: TrayPhase::from_core(snapshot.phase),
            detail: snapshot.detail().to_string(),
            retry_available: snapshot.retry_available,
            held_players: snapshot
                .held_players
                .iter()
                .filter(|player| player.is_held())
                .map(|player| player.identity.clone())
                .collect(),
        }
    }

    /// T27: whether the tray offers "Resume media" right now.
    pub fn offers_resume_media(&self) -> bool {
        !self.held_players.is_empty()
    }

    /// T26: whether the tray offers "Retry failed take" right now.
    pub fn offers_retry(&self) -> bool {
        self.retry_available
    }

    /// The tooltip description: the phase, then the bounded plain-text last
    /// transcript. HTML/control whitespace is flattened so the host cannot
    /// render the detail as markup or as a multi-line surprise.
    pub fn tooltip_description(&self) -> String {
        format!("{} — {}", self.phase.label(), bounded_detail(&self.detail))
    }
}

/// Collapse whitespace and cap the detail at [`DETAIL_MAX_CHARS`] characters.
pub fn bounded_detail(detail: &str) -> String {
    let flattened = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= DETAIL_MAX_CHARS {
        return flattened;
    }
    let mut out: String = flattened
        .chars()
        .take(DETAIL_MAX_CHARS.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

/// Commands the GUI sends to the tray thread. Sending is a non-blocking
/// unbounded enqueue; the D-Bus work happens on the tray thread.
#[cfg(target_os = "linux")]
pub enum TrayCommand {
    SetState(TrayState),
    Shutdown,
}

/// The tray model and its `ksni::Tray` implementation.
#[cfg(target_os = "linux")]
pub struct ProbeTray {
    events: Sender<HostEvent>,
    state: TrayState,
    online: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl ProbeTray {
    /// Build the tray. Menu callbacks and activation forward to the GUI
    /// through `events`; nothing here blocks.
    pub fn new(events: Sender<HostEvent>) -> Self {
        Self::with_online(events, Arc::new(AtomicBool::new(true)))
    }

    /// Build the tray with a shared watcher-online flag (the thread reads it
    /// after the first registration attempt to avoid reporting a tray that
    /// never reached a host as ready).
    pub fn with_online(events: Sender<HostEvent>, online: Arc<AtomicBool>) -> Self {
        Self {
            events,
            state: TrayState::default(),
            online,
        }
    }

    /// Replace the state the next property read reports.
    pub fn set_state(&mut self, state: TrayState) {
        self.state = state;
    }

    /// The state the tray currently displays, for probes.
    pub fn state(&self) -> &TrayState {
        &self.state
    }

    fn standard(label: &str, activate: impl Fn(&mut Self) + Send + 'static) -> MenuItem<Self> {
        StandardItem {
            label: label.to_string(),
            activate: Box::new(activate),
            ..Default::default()
        }
        .into()
    }

    fn standard_enabled(
        label: &str,
        enabled: bool,
        activate: impl Fn(&mut Self) + Send + 'static,
    ) -> MenuItem<Self> {
        StandardItem {
            label: label.to_string(),
            enabled,
            activate: Box::new(activate),
            ..Default::default()
        }
        .into()
    }
}

#[cfg(target_os = "linux")]
impl Tray for ProbeTray {
    fn id(&self) -> String {
        "warp-scribe".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn title(&self) -> String {
        "Warp Scribe".into()
    }

    fn status(&self) -> Status {
        // Quickshell's SNI host hides Passive items; an idle dictation app
        // must stay visible in the tray.
        Status::Active
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![phase_icon(self.state.phase)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Warp Scribe".into(),
            description: self.state.tooltip_description(),
            ..Default::default()
        }
    }

    /// Left click opens the main window; the menu stays on right click
    /// because `MENU_ON_ACTIVATE` is the default `false`.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.send(HostEvent::Open);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let open = self.events.clone();
        let history = self.events.clone();
        let settings = self.events.clone();
        let start = self.events.clone();
        let stop = self.events.clone();
        let retry = self.events.clone();
        let resume = self.events.clone();
        let quit = self.events.clone();
        let active = self.state.phase != TrayPhase::Idle && self.state.phase != TrayPhase::Error;
        vec![
            Self::standard("Open Warp Scribe", move |_| {
                let _ = open.send(HostEvent::Open);
            }),
            MenuItem::Separator,
            Self::standard_enabled("Start dictation", !active, move |_| {
                let _ = start.send(HostEvent::Start);
            }),
            Self::standard_enabled("Stop dictation", active, move |_| {
                let _ = stop.send(HostEvent::Stop);
            }),
            MenuItem::Separator,
            Self::standard("History", move |_| {
                let _ = history.send(HostEvent::OpenHistory);
            }),
            Self::standard("Settings", move |_| {
                let _ = settings.send(HostEvent::OpenSettings);
            }),
            MenuItem::Separator,
            Self::standard_enabled("Retry failed take", self.state.offers_retry(), move |_| {
                let _ = retry.send(HostEvent::RetryLast);
            }),
            Self::standard_enabled(
                "Resume media",
                self.state.offers_resume_media(),
                move |_| {
                    let _ = resume.send(HostEvent::MediaResume);
                },
            ),
            MenuItem::Separator,
            StandardItem {
                label: format!("Phase: {}", self.state.phase.label()),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            Self::standard("Quit", move |_| {
                let _ = quit.send(HostEvent::Quit);
            }),
        ]
    }

    /// The StatusNotifier watcher went away. ksni keeps the tray object and
    /// re-registers it when the watcher returns; returning `true` keeps the
    /// service alive instead of closing it. The host shows the tray as
    /// unavailable until `watcher_online` reports it back.
    fn watcher_offline(&self, reason: OfflineReason) -> bool {
        self.online.store(false, Ordering::SeqCst);
        tracing::warn!("StatusNotifier host went offline ({reason:?}); retrying");
        let _ = self.events.send(HostEvent::TrayFailed(
            "StatusNotifier host unavailable; retrying".into(),
        ));
        true
    }

    fn watcher_online(&self) {
        self.online.store(true, Ordering::SeqCst);
        tracing::info!("StatusNotifier host is back; tray re-registered");
        let _ = self.events.send(HostEvent::TrayReady);
    }
}

fn rgb(color: Rgba) -> [u8; 3] {
    [
        (color.r * 255.0).round().clamp(0.0, 255.0) as u8,
        (color.g * 255.0).round().clamp(0.0, 255.0) as u8,
        (color.b * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// The live palette's phase tint for the T08 tray glyph. Both the Linux ksni
/// pixmap and the Windows HICON are rasterized with this mapping.
pub fn phase_tint(phase: TrayPhase) -> [u8; 3] {
    let ramp = palette::current_ramp();
    match phase {
        TrayPhase::Idle => rgb(ramp.text_muted),
        TrayPhase::Recording => rgb(ramp.accent),
        TrayPhase::Transcribing => rgb(palette::MARK_SECOND),
        TrayPhase::Error => rgb(palette::DANGER),
    }
}

/// The T08 tray glyph for a phase, tinted with the live palette's phase
/// colour and rasterized to a 32×32 ARGB32 pixmap for ksni.
#[cfg(target_os = "linux")]
pub fn phase_icon(phase: TrayPhase) -> Icon {
    let size = TRAY_ICON_SIZE;
    let data = tray_icon::pixmap(phase, size, phase_tint(phase));
    Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}

/// The GUI-side handle to the tray thread.
#[cfg(target_os = "linux")]
pub struct TrayLink {
    commands: tokio::sync::mpsc::UnboundedSender<TrayCommand>,
    done: Option<std::sync::mpsc::Receiver<()>>,
    join: Option<JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl TrayLink {
    /// Start the tray thread. The spawn result arrives as
    /// [`HostEvent::TrayReady`] or [`HostEvent::TrayFailed`] on `events`; this
    /// call itself never touches D-Bus and never blocks.
    pub fn spawn(events: Sender<HostEvent>) -> Self {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (commands, mut command_rx) = tokio::sync::mpsc::unbounded_channel::<TrayCommand>();
        let for_thread = events.clone();

        let join = thread::Builder::new()
            .name("warp-scribe-tray".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => {
                        runtime.block_on(async move {
                            let online = Arc::new(AtomicBool::new(true));
                            let tray_online = Arc::clone(&online);
                            let tray = ProbeTray::with_online(for_thread.clone(), tray_online);
                            match tray.assume_sni_available(true).spawn().await {
                                Ok(handle) => {
                                    // If the watcher was missing during the
                                    // first attempt, ksni called
                                    // `watcher_offline` (which already
                                    // reported the failure); don't overwrite
                                    // that with a false Ready.
                                    if online.load(Ordering::SeqCst) {
                                        let _ = for_thread.send(HostEvent::TrayReady);
                                    }
                                    while let Some(command) = command_rx.recv().await {
                                        match command {
                                            TrayCommand::SetState(state) => {
                                                handle
                                                    .update(move |tray| tray.set_state(state))
                                                    .await;
                                            }
                                            TrayCommand::Shutdown => {
                                                handle.shutdown().await;
                                                break;
                                            }
                                        }
                                    }
                                }
                                Err(error) => {
                                    let _ =
                                        for_thread.send(HostEvent::TrayFailed(error.to_string()));
                                }
                            }
                        });
                    }
                    Err(error) => {
                        let _ = for_thread.send(HostEvent::TrayFailed(error.to_string()));
                    }
                }
                let _ = done_tx.send(());
            });

        let join = match join {
            Ok(join) => Some(join),
            Err(error) => {
                let _ = events.send(HostEvent::TrayFailed(format!(
                    "could not start the tray thread: {error}"
                )));
                None
            }
        };
        Self {
            commands,
            done: Some(done_rx),
            join,
        }
    }

    /// Queue a state change for the tray thread. Non-blocking by construction:
    /// an unbounded channel send only fails when the thread is gone.
    pub fn set_state(&self, state: TrayState) {
        let _ = self.commands.send(TrayCommand::SetState(state));
    }

    /// Ask the tray thread to shut its D-Bus service down, then wait a
    /// bounded time for it. Explicit quit only.
    pub fn shutdown(&mut self) {
        let _ = self.commands.send(TrayCommand::Shutdown);
        let finished = self
            .done
            .as_ref()
            .is_some_and(|done| done.recv_timeout(SHUTDOWN_WAIT).is_ok());
        if finished {
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        } else {
            tracing::warn!(
                "tray did not finish shutting down within {SHUTDOWN_WAIT:?}; leaving it for process exit"
            );
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for TrayLink {
    fn drop(&mut self) {
        let _ = self.commands.send(TrayCommand::Shutdown);
    }
}

#[cfg(windows)]
pub use crate::tray_windows::TrayLink;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn labels(menu: &[MenuItem<ProbeTray>]) -> Vec<String> {
        menu.iter()
            .filter_map(|item| match item {
                MenuItem::Standard(standard) => Some(standard.label.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn core_phases_map_to_the_four_tray_phases() {
        assert_eq!(TrayPhase::from_core(CorePhase::Idle), TrayPhase::Idle);
        assert_eq!(
            TrayPhase::from_core(CorePhase::Connecting),
            TrayPhase::Recording
        );
        assert_eq!(
            TrayPhase::from_core(CorePhase::Recording),
            TrayPhase::Recording
        );
        assert_eq!(
            TrayPhase::from_core(CorePhase::Finalising),
            TrayPhase::Transcribing
        );
        assert_eq!(TrayPhase::from_core(CorePhase::Error), TrayPhase::Error);
        assert_eq!(TrayPhase::Idle.label(), "Idle");
        assert_eq!(TrayPhase::Recording.label(), "Recording");
        assert_eq!(TrayPhase::Transcribing.label(), "Transcribing");
        assert_eq!(TrayPhase::Error.label(), "Error");
    }

    #[test]
    fn left_click_and_menu_items_post_gui_events() {
        let (tx, rx) = mpsc::channel();
        let mut tray = ProbeTray::new(tx);

        tray.activate(0, 0);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Ok(HostEvent::Open)
        ));

        let menu = tray.menu();
        let labels = labels(&menu);
        assert!(labels.contains(&"Open Warp Scribe".to_string()));
        assert!(labels.contains(&"Start dictation".to_string()));
        assert!(labels.contains(&"Stop dictation".to_string()));
        assert!(labels.contains(&"History".to_string()));
        assert!(labels.contains(&"Settings".to_string()));
        assert!(labels.contains(&"Retry failed take".to_string()));
        assert!(labels.contains(&"Resume media".to_string()));
        assert!(labels.contains(&"Quit".to_string()));
        assert!(labels.iter().any(|label| label == "Phase: Idle"));

        for item in menu {
            if let MenuItem::Standard(standard) = &item {
                match standard.label.as_str() {
                    "Start dictation" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::Start)
                        ));
                    }
                    "Stop dictation" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::Stop)
                        ));
                    }
                    "History" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::OpenHistory)
                        ));
                    }
                    "Settings" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::OpenSettings)
                        ));
                    }
                    "Retry failed take" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::RetryLast)
                        ));
                    }
                    "Resume media" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::MediaResume)
                        ));
                    }
                    "Quit" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(HostEvent::Quit)
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn menu_enablement_follows_phase_retry_and_held_media() {
        let (tx, _rx) = mpsc::channel();
        let mut tray = ProbeTray::new(tx.clone());

        let enabled = |tray: &ProbeTray, label: &str| -> bool {
            tray.menu()
                .iter()
                .find_map(|item| match item {
                    MenuItem::Standard(standard) if standard.label == label => {
                        Some(standard.enabled)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{label} row missing"))
        };

        // Idle: Start is available, Stop is not; no retry and nothing held.
        assert!(enabled(&tray, "Start dictation"));
        assert!(!enabled(&tray, "Stop dictation"));
        assert!(!enabled(&tray, "Retry failed take"));
        assert!(!enabled(&tray, "Resume media"));

        // Recording with a failed take and a held player: Stop, Retry and
        // Resume are enabled; Start is not. No label carries the transcript.
        tray.set_state(TrayState {
            phase: TrayPhase::Recording,
            detail: "a secret transcript sentence".into(),
            retry_available: true,
            held_players: vec!["Spotify".into()],
        });
        assert!(!enabled(&tray, "Start dictation"));
        assert!(enabled(&tray, "Stop dictation"));
        assert!(enabled(&tray, "Retry failed take"));
        assert!(enabled(&tray, "Resume media"));
        for item in tray.menu() {
            if let MenuItem::Standard(standard) = item {
                assert!(
                    !standard.label.contains("secret transcript"),
                    "menu labels never carry transcript text: {}",
                    standard.label
                );
            }
        }
        assert!(
            tray.tool_tip()
                .description
                .contains("a secret transcript sentence")
        );
        assert!(tray.tool_tip().description.starts_with("Recording — "));

        // After the media is released and the retry is gone, both rows are
        // disabled again (the actions disappear functionally).
        tray.set_state(TrayState {
            phase: TrayPhase::Idle,
            detail: "No transcript yet".into(),
            retry_available: false,
            held_players: Vec::new(),
        });
        assert!(enabled(&tray, "Start dictation"));
        assert!(!enabled(&tray, "Stop dictation"));
        assert!(!enabled(&tray, "Retry failed take"));
        assert!(!enabled(&tray, "Resume media"));
    }

    #[test]
    fn losing_the_sni_host_reports_unavailable_and_keeps_retrying() {
        let (tx, rx) = mpsc::channel();
        let tray = ProbeTray::new(tx);
        assert!(
            tray.watcher_offline(OfflineReason::No),
            "the tray service must stay alive for the watcher to return"
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Ok(HostEvent::TrayFailed(reason)) if reason.contains("unavailable")
        ));
        tray.watcher_online();
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Ok(HostEvent::TrayReady)
        ));
    }

    #[test]
    fn tooltip_is_phase_labeled_flat_and_bounded() {
        let state = TrayState {
            phase: TrayPhase::Recording,
            detail: format!("  hello\n\tworld  {}", "x".repeat(400)),
            retry_available: false,
            held_players: Vec::new(),
        };
        let description = state.tooltip_description();
        assert!(description.starts_with("Recording — hello world "));
        assert!(!description.contains('\n'));
        assert!(!description.contains('\t'));
        let detail = bounded_detail(&state.detail);
        assert!(detail.chars().count() <= DETAIL_MAX_CHARS);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn the_tray_state_comes_from_the_core_snapshot() {
        let snapshot = crate::core_host::CoreSnapshot {
            phase: CorePhase::Finalising,
            last_transcript: Some("hello".into()),
            retry_available: true,
            held_players: vec![crate::core_host::HeldPlayer {
                identity: "Spotify".into(),
                mode: "paused".into(),
            }],
            ..Default::default()
        };
        let state = TrayState::from_snapshot(&snapshot);
        assert_eq!(state.phase, TrayPhase::Transcribing);
        assert_eq!(state.detail, "hello");
        assert_eq!(state.tooltip_description(), "Transcribing — hello");
        assert!(state.offers_retry());
        assert!(state.offers_resume_media());
        assert_eq!(state.held_players, vec!["Spotify".to_string()]);

        let error = crate::core_host::CoreSnapshot {
            phase: CorePhase::Error,
            last_error: Some("the microphone is unavailable".into()),
            ..Default::default()
        };
        let state = TrayState::from_snapshot(&error);
        assert_eq!(state.phase, TrayPhase::Error);
        assert!(state.tooltip_description().contains("microphone"));
    }

    #[test]
    fn every_phase_has_a_distinct_argb32_pixmap() {
        let icons: Vec<Icon> = [
            TrayPhase::Idle,
            TrayPhase::Recording,
            TrayPhase::Transcribing,
            TrayPhase::Error,
        ]
        .into_iter()
        .map(phase_icon)
        .collect();
        for icon in &icons {
            assert_eq!(icon.width, TRAY_ICON_SIZE as i32);
            assert_eq!(icon.height, TRAY_ICON_SIZE as i32);
            assert_eq!(icon.data.len(), TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4);
        }
        for (index, first) in icons.iter().enumerate() {
            for second in icons.iter().skip(index + 1) {
                assert_ne!(first.data, second.data, "each phase draws its own icon");
            }
        }
    }
}
