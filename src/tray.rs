//! The StatusNotifier tray: a throwaway T07 probe of the `ksni 0.3` seam.
//!
//! The tray runs on its own thread with a current-thread Tokio runtime; the
//! GPUI thread never touches D-Bus. Menu and activation callbacks only send
//! an [`AppEvent`] down a plain channel, and state updates from the UI are
//! queued on an unbounded channel and applied on the tray thread. That is the
//! "updates do not block the GPUI thread" half of the T07 gate.
//!
//! Left click activates [`ProbeTray::activate`] which asks for the main
//! window; the right-click menu carries open, the overlay toggles, a phase
//! probe verb and the explicit quit path.

use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gpui::Rgba;
use ksni::menu::StandardItem;
use ksni::{Category, Icon, MenuItem, Status, ToolTip, Tray, TrayMethods};
use warpui_kit_core::palette;

use crate::host::AppEvent;

/// The largest plain-text detail the tooltip carries, in characters.
pub const DETAIL_MAX_CHARS: usize = 160;

/// The tray's icon size. `ksni::Icon` carries ARGB32 pixels.
pub const TRAY_ICON_SIZE: usize = 32;

/// The four phases the tray shows, matching the plan's idle/recording/
/// transcribing/error set.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    Transcribing,
    Error,
}

impl Phase {
    /// The word the tooltip and the probe UI show for this phase.
    pub fn label(self) -> &'static str {
        match self {
            Phase::Idle => "Idle",
            Phase::Listening => "Listening",
            Phase::Transcribing => "Transcribing",
            Phase::Error => "Error",
        }
    }

    /// The next phase in the probe's cycle; the real app derives the phase
    /// from the core session instead.
    pub fn next(self) -> Self {
        match self {
            Phase::Idle => Phase::Listening,
            Phase::Listening => Phase::Transcribing,
            Phase::Transcribing => Phase::Error,
            Phase::Error => Phase::Idle,
        }
    }
}

/// What the tray shows. The real tray also carries the bounded last
/// transcript; the probe's detail is a stand-in line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayState {
    pub phase: Phase,
    pub detail: String,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            detail: "No transcript yet".into(),
        }
    }
}

impl TrayState {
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
pub enum TrayCommand {
    SetState(TrayState),
    Shutdown,
}

/// The tray model and its `ksni::Tray` implementation.
pub struct ProbeTray {
    events: Sender<AppEvent>,
    state: TrayState,
}

impl ProbeTray {
    /// Build the probe tray. Menu callbacks and activation forward to the GUI
    /// through `events`; nothing here blocks.
    pub fn new(events: Sender<AppEvent>) -> Self {
        Self {
            events,
            state: TrayState::default(),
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
}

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
        let _ = self.events.send(AppEvent::Open);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let open = self.events.clone();
        let show = self.events.clone();
        let hide = self.events.clone();
        let cycle = self.events.clone();
        let quit = self.events.clone();
        vec![
            Self::standard("Open Warp Scribe", move |_| {
                let _ = open.send(AppEvent::Open);
            }),
            Self::standard("Show overlay", move |_| {
                let _ = show.send(AppEvent::ShowOverlay);
            }),
            Self::standard("Hide overlay", move |_| {
                let _ = hide.send(AppEvent::HideOverlay);
            }),
            MenuItem::Separator,
            StandardItem {
                label: format!("Phase: {}", self.state.phase.label()),
                enabled: false,
                ..Default::default()
            }
            .into(),
            Self::standard("Advance phase (probe)", move |_| {
                let _ = cycle.send(AppEvent::CyclePhase);
            }),
            MenuItem::Separator,
            Self::standard("Quit", move |_| {
                let _ = quit.send(AppEvent::Quit);
            }),
        ]
    }
}

fn rgb(color: Rgba) -> [u8; 3] {
    [
        (color.r * 255.0).round().clamp(0.0, 255.0) as u8,
        (color.g * 255.0).round().clamp(0.0, 255.0) as u8,
        (color.b * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// A small perfunctory tray glyph for the probe: a filled disc in the
/// phase's colour with a dark five-bar voice mark. The real phase icons
/// replace this in T23; the point here is that each phase has a distinct
/// ARGB32 pixmap the SNI host can show.
pub fn phase_icon(phase: Phase) -> Icon {
    let ramp = palette::current_ramp();
    let (fill, ink) = match phase {
        Phase::Idle => (rgb(ramp.text), rgb(ramp.well)),
        Phase::Listening => (rgb(ramp.accent), rgb(ramp.on_accent)),
        Phase::Transcribing => (rgb(palette::MARK_SECOND), rgb(ramp.well)),
        Phase::Error => (rgb(palette::DANGER), rgb(ramp.on_accent)),
    };
    let size = TRAY_ICON_SIZE;
    let mut data = Vec::with_capacity(size * size * 4);
    let center = size as f32 / 2.0;
    let radius = center - 1.0;
    // five bars: (x offset from centre, half height)
    let bars = [
        (-6.0_f32, 4.0_f32),
        (-3.0, 7.0),
        (0.0, 10.0),
        (3.0, 7.0),
        (6.0, 4.0),
    ];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            let in_disc = dx * dx + dy * dy <= radius * radius;
            let in_bar = bars.iter().any(|(offset, half_height)| {
                (dx - *offset).abs() <= 1.0 && dy.abs() <= *half_height
            });
            let [r, g, b] = if in_disc && in_bar {
                ink
            } else if in_disc {
                fill
            } else {
                [0, 0, 0]
            };
            let alpha = if in_disc { 0xFF } else { 0x00 };
            // ARGB32, network byte order.
            data.extend_from_slice(&[alpha, r, g, b]);
        }
    }
    Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}

/// The GUI-side handle to the tray thread.
pub struct TrayLink {
    commands: tokio::sync::mpsc::UnboundedSender<TrayCommand>,
    done: Option<std::sync::mpsc::Receiver<()>>,
    join: Option<JoinHandle<()>>,
}

/// How long explicit quit waits for the tray's D-Bus teardown before leaving
/// the already-signalled thread for process exit.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(800);

impl TrayLink {
    /// Start the tray thread. The spawn result arrives as
    /// [`AppEvent::TrayReady`] or [`AppEvent::TrayFailed`] on `events`; this
    /// call itself never touches D-Bus and never blocks.
    pub fn spawn(events: Sender<AppEvent>) -> Self {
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
                            let tray = ProbeTray::new(for_thread.clone());
                            match tray.assume_sni_available(true).spawn().await {
                                Ok(handle) => {
                                    let _ = for_thread.send(AppEvent::TrayReady);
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
                                        for_thread.send(AppEvent::TrayFailed(error.to_string()));
                                }
                            }
                        });
                    }
                    Err(error) => {
                        let _ = for_thread.send(AppEvent::TrayFailed(error.to_string()));
                    }
                }
                let _ = done_tx.send(());
            });

        let join = match join {
            Ok(join) => Some(join),
            Err(error) => {
                let _ = events.send(AppEvent::TrayFailed(format!(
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

impl Drop for TrayLink {
    fn drop(&mut self) {
        let _ = self.commands.send(TrayCommand::Shutdown);
    }
}

#[cfg(test)]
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
    fn phase_cycle_and_labels_cover_the_four_states() {
        let mut phase = Phase::Idle;
        let mut seen = vec![phase.label()];
        for _ in 0..3 {
            phase = phase.next();
            seen.push(phase.label());
        }
        assert_eq!(seen, ["Idle", "Listening", "Transcribing", "Error"]);
        assert_eq!(Phase::Error.next(), Phase::Idle);
    }

    #[test]
    fn left_click_and_menu_items_post_gui_events() {
        let (tx, rx) = mpsc::channel();
        let mut tray = ProbeTray::new(tx);

        tray.activate(0, 0);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Ok(AppEvent::Open)
        ));

        let menu = tray.menu();
        let labels = labels(&menu);
        assert!(labels.contains(&"Open Warp Scribe".to_string()));
        assert!(labels.contains(&"Show overlay".to_string()));
        assert!(labels.contains(&"Hide overlay".to_string()));
        assert!(labels.contains(&"Quit".to_string()));
        assert!(labels.iter().any(|label| label == "Phase: Idle"));

        for item in menu {
            if let MenuItem::Standard(standard) = &item {
                match standard.label.as_str() {
                    "Show overlay" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(AppEvent::ShowOverlay)
                        ));
                    }
                    "Hide overlay" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(AppEvent::HideOverlay)
                        ));
                    }
                    "Advance phase (probe)" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(AppEvent::CyclePhase)
                        ));
                    }
                    "Quit" => {
                        (standard.activate)(&mut tray);
                        assert!(matches!(
                            rx.recv_timeout(Duration::from_millis(200)),
                            Ok(AppEvent::Quit)
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn tooltip_is_phase_labeled_flat_and_bounded() {
        let state = TrayState {
            phase: Phase::Listening,
            detail: format!("  hello\n\tworld  {}", "x".repeat(400)),
        };
        let description = state.tooltip_description();
        assert!(description.starts_with("Listening — hello world "));
        assert!(!description.contains('\n'));
        assert!(!description.contains('\t'));
        let detail = bounded_detail(&state.detail);
        assert!(detail.chars().count() <= DETAIL_MAX_CHARS);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn every_phase_has_a_distinct_argb32_pixmap() {
        let icons: Vec<Icon> = [
            Phase::Idle,
            Phase::Listening,
            Phase::Transcribing,
            Phase::Error,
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
