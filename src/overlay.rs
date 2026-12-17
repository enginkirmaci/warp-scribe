//! The live overlay: a non-focusing Wayland layer-shell surface created per
//! take/finished card and removed when done, with a Windows topmost
//! click-through window carrying the same view and state language.
//!
//! T07 proved the surface contract on this desktop: a `WindowKind::LayerShell`
//! window on the overlay layer, anchored to the bottom edge only (horizontally
//! centred, as wide as its card), `KeyboardInteractivity::None`, `focus:
//! false`, a transparent background, no `cx.activate`, and an input region
//! cleared right after creation so pointer input passes through. Layer-shell
//! options are creation-time in this GPUI: state changes swap the view inside
//! one window, and "done"/"hidden" remove it so the next take creates a fresh
//! one.
//!
//! On Windows the same [`OverlayView`] renders in a raw GPUI window whose
//! exact native HWND is restyled and positioned by `overlay_windows`: a
//! topmost, non-activating, click-through tool window at the bottom-centre of
//! the appropriate monitor's work area. The Windows surface is deliberately an
//! opaque, square, full-window card: the transparent surround, rounded corners
//! and drop shadow are the Linux layer-shell look only. `set_input_region` is a
//! no-op in GPUI's Windows backend, so the native extended styles are what
//! makes the rectangle pointer-transparent there. Layer-shell types and options
//! stay Linux-only; the state language, timings, 13 bands, `show_popup` and
//! `reduce_motion` handling are shared unchanged.
//!
//! T24 carries the old HUD state language and timing feel without the old
//! QML: preparing, listening (throttled partial tail + thirteen real audio
//! bands), transcribing, done/copied (800 ms), no speech (1,200 ms) and error
//! (1,600 ms). The host owns the phase/outcome machine and the old 80 ms level
//! and 250 ms partial cadences; this view draws what the host reports and has
//! no focusable elements or input handlers.

#[cfg(target_os = "linux")]
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::prelude::*;
use gpui::{
    Context, Entity, FontWeight, IntoElement, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, point, px, relative, size,
};
use warp_scribe_core::session::Phase;
use warpui_kit_core::about::{self, AppId};
use warpui_kit_core::palette;

use crate::host::Host;
use crate::hud::BANDS;
use crate::theme;

/// The layer-shell namespace, for compositor rules and for identifying the
/// surface in `hyprctl layers`.
pub const OVERLAY_NAMESPACE: &str = "warp-scribe-overlay";

/// The overlay's footprint: a compact card centred at the bottom, small
/// enough that it does not span the screen. The input region is cleared, so
/// the whole rectangle is pointer-transparent regardless.
pub const OVERLAY_WIDTH: f32 = 520.;
pub const OVERLAY_HEIGHT: f32 = 124.;
/// The rendered card footprint. Linux keeps the 480x92 rounded card inside the
/// transparent 520x124 layer surface; Windows paints an opaque square card that
/// fills the whole window (no transparent surround, no rounded corners, no
/// shadow).
#[cfg(target_os = "linux")]
pub const OVERLAY_CARD_WIDTH: f32 = OVERLAY_WIDTH - 40.;
#[cfg(not(target_os = "linux"))]
pub const OVERLAY_CARD_WIDTH: f32 = OVERLAY_WIDTH;
#[cfg(target_os = "linux")]
pub const OVERLAY_CARD_HEIGHT: f32 = OVERLAY_HEIGHT - 32.;
#[cfg(not(target_os = "linux"))]
pub const OVERLAY_CARD_HEIGHT: f32 = OVERLAY_HEIGHT;
/// Gap between the overlay and the bottom screen edge.
pub const OVERLAY_BOTTOM_MARGIN: f32 = 40.;

/// The old HUD timing feel: Done/Copied 800 ms, No speech 1,200 ms, Error
/// 1,600 ms. These are the accepted old values (T24), not new timings.
pub const DONE_MS: u64 = 800;
pub const COPIED_MS: u64 = 800;
pub const NO_SPEECH_MS: u64 = 1_200;
pub const ERROR_MS: u64 = 1_600;

/// The maximum characters a safe error sentence shows.
pub const ERROR_MAX_CHARS: usize = 160;
/// The default safe sentence when the core reports no readable error.
pub const SAFE_ERROR_FALLBACK: &str =
    "Dictation failed. Check the tray or main window for details.";

/// Whether this session can create the non-focusing overlay, or why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayPolicy {
    /// Wayland: request `zwlr_layer_shell_v1`. If the compositor does not
    /// advertise it, window creation fails and the host records the reason;
    /// no focusable window is substituted.
    WaylandLayerShell,
    /// Windows: a native topmost, non-activating, click-through tool window.
    /// The host applies and validates the Win32 styles after GPUI creates the
    /// window; a failure removes the window and records the reason.
    WindowsTopmost,
    /// No overlay: the reason is logged and shown in the main window.
    Disabled(String),
}

impl OverlayPolicy {
    /// Decide from the platform and, on Linux, the process environment.
    /// GPUI's Linux backend selects Wayland whenever `WAYLAND_DISPLAY` is
    /// non-empty and falls back to X11 only when it is not, so this matches
    /// the backend GPUI will connect to. Windows always has the native path;
    /// a styling or positioning failure is reported when a window is opened.
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            let wayland =
                std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
            if wayland {
                Self::WaylandLayerShell
            } else {
                Self::Disabled(
                    "not a Wayland session: layer-shell is unavailable, so the overlay is disabled; the tray and main window still carry state".into(),
                )
            }
        }
        #[cfg(target_os = "windows")]
        {
            Self::WindowsTopmost
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Self::Disabled(
                "the live overlay is only available on Wayland and Windows; it is not available on this platform".into(),
            )
        }
    }

    /// The reason the overlay is disabled, if it is.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::WaylandLayerShell | Self::WindowsTopmost => None,
            Self::Disabled(reason) => Some(reason),
        }
    }
}

/// The full overlay state language. The view and the host's phase/outcome
/// machine share these variants; `Hidden` means no overlay window is wanted.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum OverlayMode {
    #[default]
    Hidden,
    Preparing,
    Listening,
    Transcribing,
    Done,
    Copied,
    NoSpeech,
    Error {
        message: String,
    },
}

impl OverlayMode {
    /// The state for an active core phase, or `Hidden` for idle/error (error
    /// is driven by the error outcome/snapshot so it can dismiss).
    pub fn from_phase(phase: Phase) -> Self {
        match phase {
            Phase::Connecting => Self::Preparing,
            Phase::Recording => Self::Listening,
            Phase::Finalising => Self::Transcribing,
            Phase::Idle | Phase::Error => Self::Hidden,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Preparing | Self::Listening | Self::Transcribing)
    }

    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::Copied | Self::NoSpeech | Self::Error { .. }
        )
    }

    pub fn is_visible(&self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// How long a finished card stays up before the host hides the overlay.
    pub fn finished_duration(&self) -> Option<std::time::Duration> {
        let ms = match self {
            Self::Done => DONE_MS,
            Self::Copied => COPIED_MS,
            Self::NoSpeech => NO_SPEECH_MS,
            Self::Error { .. } => ERROR_MS,
            _ => return None,
        };
        Some(std::time::Duration::from_millis(ms))
    }

    /// The heading the overlay shows for this state.
    pub fn heading(&self) -> &'static str {
        match self {
            Self::Hidden => "",
            Self::Preparing => "Preparing…",
            Self::Listening => "Listening…",
            Self::Transcribing => "Transcribing…",
            Self::Done => "Done",
            Self::Copied => "Copied",
            Self::NoSpeech => "No speech",
            Self::Error { .. } => "Error",
        }
    }

    /// The detail text: live partial tail while listening (empty until the
    /// first partial arrives — the overlay shows only the Listening heading,
    /// the level animation and the live text), a safe sentence on error, or the
    /// short state description. The view clamps it to two lines; the listening
    /// state uses the title type step.
    pub fn detail(&self, partial: Option<&str>) -> String {
        match self {
            Self::Hidden => String::new(),
            Self::Preparing => "Getting the microphone ready".into(),
            Self::Listening => partial
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_default(),
            Self::Transcribing => "Finishing the take".into(),
            Self::Done => "Inserted at the cursor".into(),
            Self::Copied => "Transcript copied to the clipboard".into(),
            Self::NoSpeech => "Nothing was transcribed".into(),
            Self::Error { message } => message.clone(),
        }
    }
}

/// The heading for a core phase (the T21 helper kept for the phase map
/// probes); the overlay itself renders [`OverlayMode`].
pub fn phase_heading(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "Ready",
        Phase::Connecting => "Preparing…",
        Phase::Recording => "Listening…",
        Phase::Finalising => "Transcribing…",
        Phase::Error => "Error",
    }
}

/// Flatten whitespace/control characters and bound a live partial to the old
/// tail size. The partial is display-only and is never committed by the host.
pub fn safe_partial(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return String::new();
    }
    if flat.chars().count() <= crate::hud::PARTIAL_TAIL_CHARS {
        return flat;
    }
    let mut chars: Vec<char> = flat
        .chars()
        .rev()
        .take(crate::hud::PARTIAL_TAIL_CHARS)
        .collect();
    chars.reverse();
    format!("…{}", chars.into_iter().collect::<String>())
}

/// Produce a bounded, single-line sentence for the error card. The core's
/// error sentences are already safe (never a transcript/key); this protects
/// the surface from a long or multi-line provider sentence.
pub fn safe_error(message: Option<&str>) -> String {
    let flat = message
        .unwrap_or_default()
        .split(|ch: char| ch.is_control() || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if flat.is_empty() {
        return SAFE_ERROR_FALLBACK.into();
    }
    if flat.chars().count() <= ERROR_MAX_CHARS {
        return flat;
    }
    let mut out: String = flat.chars().take(ERROR_MAX_CHARS - 1).collect();
    out.push('…');
    out
}

/// The creation-time layer-shell options and window options for the overlay.
///
/// Returns `None` on platforms without the layer-shell window kind; the
/// policy already disables the overlay there.
#[cfg(target_os = "linux")]
pub fn overlay_window_options() -> Option<WindowOptions> {
    Some(WindowOptions {
        titlebar: None,
        // The surface is the card: anchored to the bottom edge only. With no
        // left/right anchor the compositor centres it horizontally; being
        // narrow matters because a full-width layer surface would swallow
        // pointer input along the whole bottom edge.
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT)),
        })),
        focus: false,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: OVERLAY_NAMESPACE.to_string(),
            layer: Layer::Overlay,
            anchor: Anchor::BOTTOM,
            margin: Some((px(0.), px(0.), px(OVERLAY_BOTTOM_MARGIN), px(0.))),
            keyboard_interactivity: KeyboardInteractivity::None,
            ..Default::default()
        }),
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("warp-scribe".into()),
        ..Default::default()
    })
}

#[cfg(target_os = "windows")]
pub fn overlay_window_options() -> Option<WindowOptions> {
    Some(WindowOptions {
        titlebar: None,
        // GPUI's Windows backend maps `PopUp` to a tool window that is
        // initially `WS_EX_TOPMOST`, and with `show: true` would present it
        // with `SW_SHOWNOACTIVATE` before our native setup runs. Open it
        // hidden (`show: false`) so GPUI's first frame cannot flash an
        // ordinary, activatable window: `overlay_windows` applies the
        // no-activate, click-through and topmost styles through the raw HWND,
        // positions it on the target monitor, and only then shows it
        // non-activating. The surface is opaque: there is no transparent
        // surround or rounded card on Windows.
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT)),
        })),
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some("warp-scribe".into()),
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        ..Default::default()
    })
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn overlay_window_options() -> Option<WindowOptions> {
    None
}

/// The overlay card. It reads the host's presentation state; it has no
/// focusable elements and no input handlers.
pub struct OverlayView {
    host: Entity<Host>,
}

impl OverlayView {
    pub fn new(host: Entity<Host>, cx: &mut Context<Self>) -> Self {
        cx.observe(&host, |_, _, cx| cx.notify()).detach();
        Self { host }
    }
}

impl Render for OverlayView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (mode, partial, bands) = {
            let host = self.host.read(cx);
            let mode = host.overlay_mode().clone();
            let partial = host.partial().map(str::to_string);
            let bands = host.displayed_bands();
            (mode, partial, bands)
        };
        let heading = mode.heading();
        let detail = mode.detail(partial.as_deref());
        let listening = matches!(mode, OverlayMode::Listening);
        let error = matches!(mode, OverlayMode::Error { .. });
        let glyph_color = match &mode {
            OverlayMode::Listening | OverlayMode::Preparing | OverlayMode::Transcribing => {
                theme::accent_ink()
            }
            OverlayMode::Error { .. } => palette::DANGER,
            _ => theme::text_muted(),
        };
        let detail_selector = if error {
            "scribe-overlay-error"
        } else {
            "scribe-overlay-detail"
        };
        // The live partial is the main read while listening. Keep the card
        // footprint, use the title step for that text, and let it wrap to two
        // lines; the 13 bands move into the heading row to leave the height.
        let detail_size = if listening {
            theme::font_list_title()
        } else {
            theme::font_meta()
        };

        let card = div()
            .w(px(OVERLAY_CARD_WIDTH))
            .h(px(OVERLAY_CARD_HEIGHT))
            .debug_selector(|| "scribe-overlay-card".into())
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .overflow_hidden()
            .bg(theme::popup())
            .border_1()
            .border_color(theme::line_strong());
        // The transparent surround, rounded corners and shadow are the Linux
        // look; Windows uses an opaque square card with no rounding.
        #[cfg(target_os = "linux")]
        let card = card.rounded(px(14.)).shadow_lg();

        let card = card
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(about::glyph(
                        AppId::Scribe,
                        px(theme::icon_large()),
                        glyph_color,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .debug_selector(|| "scribe-overlay-heading".into())
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(theme::font_meta()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::accent_ink())
                                    .child(heading),
                            )
                            .when(listening, |row| {
                                row.child(
                                    div()
                                        .debug_selector(|| "scribe-overlay-bands".into())
                                        .flex()
                                        .flex_shrink_0()
                                        .items_end()
                                        .gap_1()
                                        .h(px(28.))
                                        .children((0..BANDS).map(move |index| {
                                            let band = bands[index].clamp(0.0, 1.0);
                                            div()
                                                .debug_selector(move || {
                                                    format!("scribe-overlay-band-{index}")
                                                })
                                                .w(px(6.))
                                                .h(px(4. + 24. * band))
                                                .rounded_full()
                                                .bg(if band > 0.03 {
                                                    theme::accent()
                                                } else {
                                                    theme::line_strong()
                                                })
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(move || detail_selector.into())
                            .min_w_0()
                            .text_size(px(detail_size))
                            .text_color(if error {
                                theme::text()
                            } else {
                                theme::text_muted()
                            })
                            .overflow_hidden()
                            .line_clamp(2)
                            .text_ellipsis()
                            .when(listening, |text| text.line_height(relative(1.2)))
                            .child(detail),
                    ),
            );
        let surface = div()
            .size_full()
            .debug_selector(|| "scribe-overlay".into())
            .flex()
            .items_center()
            .justify_center()
            .child(card);
        // Windows' opaque window clear is white; paint the surface itself with
        // the card colour so no edge/sampling gap can show a white rim.
        #[cfg(target_os = "windows")]
        let surface = surface.bg(theme::popup());
        surface
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_overlay_options_are_a_bottom_centred_non_focusing_layer_surface() {
        let options = overlay_window_options().expect("layer-shell kind is compiled on Linux");
        assert!(!options.focus, "the overlay must never ask for focus");
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Transparent
        );
        match options.kind {
            WindowKind::LayerShell(layer) => {
                assert_eq!(layer.namespace, OVERLAY_NAMESPACE);
                assert_eq!(layer.layer, Layer::Overlay);
                assert_eq!(
                    layer.anchor,
                    Anchor::BOTTOM,
                    "bottom-only anchor centres the surface horizontally"
                );
                assert_eq!(
                    layer.keyboard_interactivity,
                    KeyboardInteractivity::None,
                    "no keyboard interactivity: the surface cannot take keyboard focus"
                );
            }
            other => panic!("expected a layer-shell window kind, got {other:?}"),
        }
        let bounds = options.window_bounds.expect("bounded").get_bounds();
        assert_eq!(bounds.size.width, px(OVERLAY_WIDTH));
        assert_eq!(bounds.size.height, px(OVERLAY_HEIGHT));
        assert_eq!(
            (OVERLAY_CARD_WIDTH, OVERLAY_CARD_HEIGHT),
            (OVERLAY_WIDTH - 40., OVERLAY_HEIGHT - 32.),
            "Linux keeps the inset rounded card inside the transparent surround"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_overlay_options_are_an_opaque_square_windows_tool_window() {
        let options = overlay_window_options().expect("the Windows overlay options are available");
        assert!(!options.focus, "the overlay must never ask for focus");
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Opaque,
            "Windows removes the overlay's visual transparency"
        );
        assert!(options.titlebar.is_none(), "the card has no titlebar");
        assert_eq!(
            options.kind,
            WindowKind::PopUp,
            "GPUI maps PopUp to an initially topmost tool window on Windows"
        );
        let bounds = options.window_bounds.expect("bounded").get_bounds();
        assert_eq!(bounds.size.width, px(OVERLAY_WIDTH));
        assert_eq!(bounds.size.height, px(OVERLAY_HEIGHT));
        assert_eq!(
            (OVERLAY_CARD_WIDTH, OVERLAY_CARD_HEIGHT),
            (OVERLAY_WIDTH, OVERLAY_HEIGHT),
            "the Windows card fills the window with no transparent surround"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_detect_selects_the_native_topmost_overlay() {
        let policy = OverlayPolicy::detect();
        assert_eq!(policy, OverlayPolicy::WindowsTopmost);
        assert_eq!(policy.reason(), None);
        assert!(
            overlay_window_options().is_some(),
            "an available Windows policy always has overlay window options"
        );
    }

    #[test]
    fn a_disabled_policy_carries_its_reason() {
        let policy = OverlayPolicy::Disabled("test reason".into());
        assert_eq!(policy.reason(), Some("test reason"));
        assert_eq!(OverlayPolicy::WaylandLayerShell.reason(), None);
        assert_eq!(OverlayPolicy::WindowsTopmost.reason(), None);
    }

    #[test]
    fn phase_headings_cover_every_core_phase() {
        assert_eq!(phase_heading(Phase::Idle), "Ready");
        assert_eq!(phase_heading(Phase::Connecting), "Preparing…");
        assert_eq!(phase_heading(Phase::Recording), "Listening…");
        assert_eq!(phase_heading(Phase::Finalising), "Transcribing…");
        assert_eq!(phase_heading(Phase::Error), "Error");
    }

    #[test]
    fn every_overlay_state_has_the_old_state_language_and_timing() {
        let cases = [
            (OverlayMode::Preparing, "Preparing…", DONE_MS),
            (OverlayMode::Listening, "Listening…", 0),
            (OverlayMode::Transcribing, "Transcribing…", 0),
            (OverlayMode::Done, "Done", DONE_MS),
            (OverlayMode::Copied, "Copied", COPIED_MS),
            (OverlayMode::NoSpeech, "No speech", NO_SPEECH_MS),
        ];
        for (mode, heading, _duration) in cases {
            assert_eq!(mode.heading(), heading);
            assert!(mode.is_visible());
        }
        assert_eq!(
            OverlayMode::Done.finished_duration(),
            Some(std::time::Duration::from_millis(800))
        );
        assert_eq!(
            OverlayMode::Copied.finished_duration(),
            Some(std::time::Duration::from_millis(800))
        );
        assert_eq!(
            OverlayMode::NoSpeech.finished_duration(),
            Some(std::time::Duration::from_millis(1_200))
        );
        let error = OverlayMode::Error {
            message: "the microphone is unavailable".into(),
        };
        assert_eq!(error.heading(), "Error");
        assert_eq!(
            error.finished_duration(),
            Some(std::time::Duration::from_millis(1_600))
        );
        assert_eq!(
            error.detail(None),
            "the microphone is unavailable",
            "the error card shows the safe sentence"
        );
        assert_eq!(OverlayMode::Listening.detail(Some("…merhaba")), "…merhaba");
        assert_eq!(
            OverlayMode::Listening.detail(None),
            "",
            "before the first partial the listening card shows no placeholder text"
        );
        assert_eq!(
            OverlayMode::Copied.detail(None),
            "Transcript copied to the clipboard"
        );
        assert!(!OverlayMode::Hidden.is_visible());
        assert!(!OverlayMode::Hidden.is_active());
        assert!(!OverlayMode::Done.is_active());
        assert!(OverlayMode::Listening.is_active());
        assert!(OverlayMode::Done.is_finished());
    }

    #[test]
    fn partial_and_error_text_are_flattened_and_bounded() {
        let long = format!("hello\n\t{}", "x".repeat(200));
        let partial = safe_partial(&long);
        assert!(partial.chars().count() <= crate::hud::PARTIAL_TAIL_CHARS + 1);
        assert!(!partial.contains('\n') && !partial.contains('\t'));
        assert_eq!(safe_partial("   "), "");

        let error = safe_error(Some("the\n microphone\tis unavailable"));
        assert_eq!(error, "the microphone is unavailable");
        assert_eq!(safe_error(None), SAFE_ERROR_FALLBACK);
        let long_error = safe_error(Some(&"e".repeat(500)));
        assert_eq!(long_error.chars().count(), ERROR_MAX_CHARS);
        assert!(long_error.ends_with('…'));
    }
}
