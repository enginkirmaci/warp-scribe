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
//! the appropriate monitor's work area. Like the Linux layer surface it is a
//! transparent window with an inset rounded card and drop shadow; GPUI's
//! Windows renderer draws through DirectComposition with a premultiplied swap
//! chain, so the transparent surround composites per pixel. `set_input_region`
//! is a no-op in GPUI's Windows backend, so the native extended styles are what
//! makes the rectangle pointer-transparent there. Layer-shell types and options
//! stay Linux-only; the state language, timings, 13 bands, `show_popup` and
//! `reduce_motion` handling are shared unchanged.
//!
//! T24 carries the old HUD state language and timing feel without the old
//! QML: preparing, listening (throttled partial tail + thirteen real audio
//! bands), transcribing (five pulsing purple dots and a purple heading/glyph,
//! deliberately separate from the listening meter), done/copied (800 ms), no
//! speech (1,200 ms) and error (1,600 ms). The host owns the phase/outcome
//! machine and the old 80 ms level and 250 ms partial cadences; this view
//! draws what the host reports. In
//! batch mode there is no live partial, so the card collapses to a compact
//! bottom-anchored pill containing only the microphone glyph and the 13-band
//! meter: no heading, status or error text is drawn. Normal overlay modes
//! remain pointer-transparent and non-focusing. `inject = "overlay"` adds an
//! interactive finished card (Copy, New dictation) and a collapsed microphone
//! button; the host toggles the native input region / click-through style and
//! the layer/window size for that state, while the surface still never
//! requests keyboard focus.

#[cfg(target_os = "linux")]
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, IntoElement, MouseMoveEvent, Render, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, point, px, relative,
    size,
};
use warp_scribe_core::session::Phase;
use warp_scribe_core::settings::{DictationMode, Engine, InjectMode};
use warpui_kit_core::about::{self, AppId};
use warpui_kit_core::controls::{self, BtnKind};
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
/// The rendered card footprint: a 480x92 rounded card inside the transparent
/// 520x124 surface on both platforms.
pub const OVERLAY_CARD_WIDTH: f32 = OVERLAY_WIDTH - 40.;
pub const OVERLAY_CARD_HEIGHT: f32 = OVERLAY_HEIGHT - 32.;
/// The single-line card height used while dictation is in batch mode.
pub const OVERLAY_BATCH_CARD_HEIGHT: f32 = 52.;
/// The compact batch card width: just the glyph and the 13-band meter, with no
/// room reserved for text.
pub const OVERLAY_BATCH_CARD_WIDTH: f32 = 152.;
/// The local-transcribing batch pill widens just enough for the right-hand
/// cancel button while keeping the microphone glyph and meter together.
pub const OVERLAY_BATCH_CANCEL_CARD_WIDTH: f32 = 184.;
/// Vertical inset from the window bottom to the card, so the live and batch
/// cards share the same bottom edge regardless of their height.
pub const OVERLAY_CARD_BOTTOM_INSET: f32 = (OVERLAY_HEIGHT - OVERLAY_CARD_HEIGHT) / 2.;
/// The interactive overlay result card: wider body with transcript, Copy and
/// New dictation actions. The window keeps the same 20/20 horizontal inset and
/// 16 px bottom inset as the normal card.
pub const OVERLAY_RESULT_CARD_HEIGHT: f32 = 164.;
pub const OVERLAY_RESULT_HEIGHT: f32 = OVERLAY_RESULT_CARD_HEIGHT + 32.;
/// The collapsed overlay-mode button: only the microphone glyph remains.
/// The standby/result microphone is a true circle: equal logical width and
/// height. The window keeps a 16 logical-px transparent surround on every
/// side; no drop shadow is drawn on this small surface (a blur larger than
/// that surround used to be clipped by the layered window as a stray line).
pub const OVERLAY_MIC_CARD_WIDTH: f32 = 64.;
pub const OVERLAY_MIC_CARD_HEIGHT: f32 = 64.;
pub const OVERLAY_MIC_WIDTH: f32 = OVERLAY_MIC_CARD_WIDTH + 32.;
pub const OVERLAY_MIC_HEIGHT: f32 = OVERLAY_MIC_CARD_HEIGHT + 32.;
/// Linux only: the card (HUD) background is 85% opaque so the desktop shows
/// faintly through the rounded card. Windows keeps the opaque card.
#[cfg(target_os = "linux")]
pub const OVERLAY_CARD_BG_OPACITY: f32 = 0.85;
/// The 13-band meter footprint in the heading row.
pub const BAND_WIDTH: f32 = 4.;
pub const BAND_MIN_HEIGHT: f32 = 3.;
pub const BAND_MAX_HEIGHT: f32 = 15.;
pub const BAND_METER_HEIGHT: f32 = 18.;
/// The indeterminate Transcribing animation: five pulsing dots in a colour
/// distinct from the listening meter.
pub const TRANSCRIBING_DOT_COUNT: usize = 5;
pub const TRANSCRIBING_DOT_SIZE: f32 = 7.;
/// Gap between the overlay and the bottom screen edge.
pub const OVERLAY_BOTTOM_MARGIN: f32 = 40.;
/// Movement in logical pixels before a press on the collapsed microphone
/// becomes a drag instead of a click.
pub const OVERLAY_MIC_DRAG_THRESHOLD: f32 = 4.;

/// The Transcribing animation colour. It is intentionally a fixed semantic
/// purple rather than the palette's listening accent, so the two active
/// states never look alike.
pub fn transcribing_accent() -> gpui::Rgba {
    palette::PURPLE_BRIGHT
}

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
    /// `inject = "overlay"` at rest: the draggable microphone button is shown
    /// as soon as the mode is selected (including at app startup) and returns
    /// after a cancelled or result-less take. Clicking it starts dictation.
    IdleMic,
    Preparing,
    Listening,
    Transcribing,
    Done,
    Copied,
    /// `inject = "overlay"` result: the transcript was copied and the
    /// interactive overlay shows it with Copy and New dictation actions.
    OverlayResult,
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
            Self::Done | Self::Copied | Self::OverlayResult | Self::NoSpeech | Self::Error { .. }
        )
    }

    /// Finished states that the overlay mode keeps interactive and collapses
    /// to a microphone button instead of dismissing after the normal card
    /// duration.
    pub fn is_overlay_actionable(&self) -> bool {
        matches!(
            self,
            Self::OverlayResult | Self::NoSpeech | Self::Error { .. }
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
            Self::Hidden | Self::IdleMic => "",
            Self::Preparing => "Preparing…",
            Self::Listening => "Listening…",
            Self::Transcribing => "Transcribing…",
            Self::Done => "Done",
            Self::Copied => "Copied",
            Self::OverlayResult => "Copied",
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
            Self::Hidden | Self::IdleMic => String::new(),
            Self::Preparing => "Getting the microphone ready".into(),
            Self::Listening => partial
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_default(),
            Self::Transcribing => "Finishing the take".into(),
            Self::Done => "Inserted at the cursor".into(),
            Self::Copied => "Transcript copied to the clipboard".into(),
            Self::OverlayResult => "Transcript copied to the clipboard".into(),
            Self::NoSpeech => "Nothing was transcribed".into(),
            Self::Error { message } => message.clone(),
        }
    }
}

/// The window/card footprint and pointer interactivity for one overlay state.
/// Normal modes keep the original transparent 520×124 surface. Overlay mode's
/// finished card is 480×164 (with a 520×196 window); its microphone is a true
/// 64×64 circle inside a 96×96 window with a 16 px transparent surround on
/// every side. The cards keep the 16 px bottom inset so they stay
/// bottom-centred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayLayout {
    pub window_width: f32,
    pub window_height: f32,
    pub card_width: f32,
    pub card_height: f32,
    pub interactive: bool,
}

/// A remembered bottom-centre anchor for the interactive overlay in logical
/// screen pixels (96-DPI units). The hidden Windows adapter converts it to
/// physical pixels on the destination monitor and clamps it to that monitor's
/// work area. `None` keeps the platform default bottom-centre placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayAnchor {
    pub x: f32,
    pub y: f32,
}

impl OverlayLayout {
    pub const STANDARD: Self = Self {
        window_width: OVERLAY_WIDTH,
        window_height: OVERLAY_HEIGHT,
        card_width: OVERLAY_CARD_WIDTH,
        card_height: OVERLAY_CARD_HEIGHT,
        interactive: false,
    };

    pub const RESULT: Self = Self {
        window_width: OVERLAY_WIDTH,
        window_height: OVERLAY_RESULT_HEIGHT,
        card_width: OVERLAY_CARD_WIDTH,
        card_height: OVERLAY_RESULT_CARD_HEIGHT,
        interactive: true,
    };

    pub const MIC: Self = Self {
        window_width: OVERLAY_MIC_WIDTH,
        window_height: OVERLAY_MIC_HEIGHT,
        card_width: OVERLAY_MIC_CARD_WIDTH,
        card_height: OVERLAY_MIC_CARD_HEIGHT,
        interactive: true,
    };

    /// A standard active card that stays pointer-interactive for its
    /// right-hand cancel X: overlay-mode dictation (cloud or local) and a
    /// local Whisper `Transcribing…` final.
    pub const DICTATION_CANCEL: Self = Self {
        window_width: OVERLAY_WIDTH,
        window_height: OVERLAY_HEIGHT,
        card_width: OVERLAY_CARD_WIDTH,
        card_height: OVERLAY_CARD_HEIGHT,
        interactive: true,
    };

    pub fn window_size(self) -> gpui::Size<gpui::Pixels> {
        size(px(self.window_width), px(self.window_height))
    }

    /// The card rectangle in window-local logical pixels; the host uses it as
    /// the interactive input region so the transparent surround stays
    /// click-through.
    pub fn card_bounds(self) -> gpui::Bounds<gpui::Pixels> {
        let x = (self.window_width - self.card_width) / 2.;
        let y = self.window_height - self.card_height - OVERLAY_CARD_BOTTOM_INSET;
        gpui::Bounds {
            origin: point(px(x), px(y)),
            size: size(px(self.card_width), px(self.card_height)),
        }
    }
}

/// Resolve the overlay window/card state from the presentation mode and the
/// overlay-mode flags. Only a finished overlay-mode state is interactive.
pub fn overlay_layout(
    mode: &OverlayMode,
    overlay_mode_enabled: bool,
    collapsed: bool,
) -> OverlayLayout {
    overlay_layout_for(mode, overlay_mode_enabled, collapsed, false)
}

/// [`overlay_layout`] with the selected dictation engine. Overlay-mode
/// dictation gains pointer interactivity for its cancel X, and a local Whisper
/// `Transcribing…` card does too; other active cards stay click-through.
pub fn overlay_layout_for(
    mode: &OverlayMode,
    overlay_mode_enabled: bool,
    collapsed: bool,
    local_engine: bool,
) -> OverlayLayout {
    if overlay_mode_enabled
        && (mode.is_overlay_actionable() || matches!(mode, OverlayMode::IdleMic))
    {
        if collapsed || matches!(mode, OverlayMode::IdleMic) {
            OverlayLayout::MIC
        } else {
            OverlayLayout::RESULT
        }
    } else if (overlay_mode_enabled
        && matches!(mode, OverlayMode::Preparing | OverlayMode::Listening))
        || (local_engine && matches!(mode, OverlayMode::Transcribing))
    {
        OverlayLayout::DICTATION_CANCEL
    } else {
        OverlayLayout::STANDARD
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
        // non-activating. The window background is transparent so GPUI's
        // DirectComposition swap chain composites the inset rounded card per
        // pixel, matching the Linux layer-shell surround.
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT)),
        })),
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        window_background: WindowBackgroundAppearance::Transparent,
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

    fn overlay_action_button(
        &self,
        selector: &'static str,
        id: &'static str,
        label: &'static str,
        kind: BtnKind,
        enabled: bool,
        action: impl Fn(&mut Host, &mut Context<Host>) + 'static,
    ) -> AnyElement {
        let host = self.host.downgrade();
        let on_click = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(host) = host.upgrade() {
                host.update(cx, |host, cx| action(host, cx));
            }
        };
        div()
            .debug_selector(move || selector.to_string())
            .child(controls::button(
                id,
                label,
                kind,
                theme::accent(),
                theme::font_control(),
                enabled,
                on_click,
            ))
            .into_any_element()
    }

    fn render_mic_button(&self, starts_dictation: bool) -> AnyElement {
        let down_host = self.host.downgrade();
        let on_mouse_down =
            move |event: &gpui::MouseDownEvent, window: &mut Window, cx: &mut App| {
                if let Some(host) = down_host.upgrade() {
                    let origin = window.bounds().origin;
                    host.update(cx, |host, cx| {
                        host.overlay_mic_pointer_down(event.position, origin, cx)
                    });
                }
            };
        let out_down_host = self.host.downgrade();
        let on_mouse_down_out = move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
            if let Some(host) = out_down_host.upgrade() {
                host.update(cx, |host, cx| host.overlay_mic_pointer_cancel(cx));
            }
        };
        #[cfg(target_os = "linux")]
        let card_bg = theme::popup().opacity(OVERLAY_CARD_BG_OPACITY);
        #[cfg(not(target_os = "linux"))]
        let card_bg = theme::popup();
        div()
            .id("scribe-overlay-mic-button")
            .debug_selector(|| "scribe-overlay-mic".into())
            .role(gpui::Role::Button)
            .aria_label(if starts_dictation {
                "Start dictation"
            } else {
                "Open overlay"
            })
            .w(px(OVERLAY_MIC_CARD_WIDTH))
            .h(px(OVERLAY_MIC_CARD_HEIGHT))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(card_bg)
            .border_1()
            .border_color(theme::line_strong())
            // Deliberately no `.shadow_lg()` on this tiny transparent layered
            // surface: its blur extends past the small client area and clips.
            // The border and fill give the round button its shape cleanly.
            .hover(|style| style.bg(palette::raised()))
            .on_mouse_down(gpui::MouseButton::Left, on_mouse_down)
            .on_mouse_down_out(on_mouse_down_out)
            .child(about::glyph(
                AppId::Scribe,
                px(theme::icon_large()),
                theme::accent_ink(),
            ))
            .into_any_element()
    }

    /// The right-hand X on an active card that can be cancelled: overlay-mode
    /// dictation or a local Whisper `Transcribing…` final. It never takes
    /// keyboard focus.
    fn render_cancel_button(
        &self,
        selector: &'static str,
        label: &'static str,
        color: gpui::Rgba,
    ) -> AnyElement {
        let host = self.host.downgrade();
        let on_click = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(host) = host.upgrade() {
                host.update(cx, |host, cx| host.overlay_cancel_active(cx));
            }
        };
        div()
            .id(selector)
            .debug_selector(move || selector.into())
            .role(gpui::Role::Button)
            .aria_label(label)
            .flex_shrink_0()
            .size(px(24.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(px(theme::font_heading()))
            .text_color(color)
            .hover(|style| style.bg(palette::raised()))
            .on_click(on_click)
            .child("×")
            .into_any_element()
    }

    fn render_result_card(&self, mode: &OverlayMode, result_text: Option<&str>) -> AnyElement {
        let error = matches!(mode, OverlayMode::Error { .. });
        let glyph_color = if error {
            palette::DANGER
        } else if matches!(mode, OverlayMode::NoSpeech) {
            theme::text_muted()
        } else {
            theme::accent_ink()
        };
        #[cfg(target_os = "linux")]
        let card_bg = theme::popup().opacity(OVERLAY_CARD_BG_OPACITY);
        #[cfg(not(target_os = "linux"))]
        let card_bg = theme::popup();

        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "scribe-overlay-glyph".into())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(about::glyph(
                        AppId::Scribe,
                        px(theme::icon_small()),
                        glyph_color,
                    )),
            )
            .child(
                div()
                    .debug_selector(|| "scribe-overlay-heading".into())
                    .min_w_0()
                    .flex_1()
                    .text_size(px(theme::font_meta()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if error {
                        palette::DANGER
                    } else {
                        theme::accent_ink()
                    })
                    .text_ellipsis()
                    .child(mode.heading()),
            )
            .child(self.overlay_action_button(
                "scribe-overlay-copy",
                "scribe-overlay-copy-btn",
                "Copy",
                BtnKind::Outline,
                result_text.is_some(),
                |host, cx| host.overlay_copy_result(cx),
            ));

        let body = if matches!(mode, OverlayMode::OverlayResult) {
            div()
                .debug_selector(|| "scribe-overlay-result-text".into())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_size(px(theme::font_body()))
                .text_color(theme::text())
                .line_clamp(3)
                .text_ellipsis()
                .child(result_text.unwrap_or_default().to_string())
        } else {
            let selector = if error {
                "scribe-overlay-error"
            } else {
                "scribe-overlay-detail"
            };
            div()
                .debug_selector(move || selector.into())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_size(px(theme::font_body()))
                .text_color(if error {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .line_clamp(3)
                .text_ellipsis()
                .child(mode.detail(None))
        };

        div()
            .w(px(OVERLAY_CARD_WIDTH))
            .h(px(OVERLAY_RESULT_CARD_HEIGHT))
            .debug_selector(|| "scribe-overlay-card".into())
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .overflow_hidden()
            .bg(card_bg)
            .border_1()
            .border_color(theme::line_strong())
            .rounded(px(10.))
            .shadow_lg()
            .child(header)
            .child(body)
            .child(
                div()
                    .flex()
                    .justify_center()
                    .child(self.overlay_action_button(
                        "scribe-overlay-new-dictation",
                        "scribe-overlay-new-btn",
                        "New dictation",
                        BtnKind::Primary(theme::on_accent()),
                        true,
                        |host, cx| host.overlay_start_dictation(cx),
                    )),
            )
            .into_any_element()
    }
}

impl Render for OverlayView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            mode,
            partial,
            band_levels,
            batch,
            overlay_enabled,
            local_engine,
            collapsed,
            result_text,
        ) = {
            let host = self.host.read(cx);
            let mode = host.overlay_mode().clone();
            let partial = host.partial().map(str::to_string);
            let band_levels = host.displayed_bands();
            let batch = host.settings().dictation_mode == DictationMode::Batch;
            let overlay_enabled = host.settings().inject == InjectMode::Overlay;
            let local_engine = host.settings().engine == Engine::Whisper;
            let collapsed = host.overlay_collapsed();
            let result_text = host.overlay_result_text().map(str::to_string);
            (
                mode,
                partial,
                band_levels,
                batch,
                overlay_enabled,
                local_engine,
                collapsed,
                result_text,
            )
        };
        // Window-wide pointer listeners, registered during paint through a
        // zero-size canvas. Unlike the root div's `.on_mouse_move`, these are
        // not gated on the pointer still hovering the shrinking microphone
        // hitbox: Windows captures the mouse on button-down, so a fast fling
        // delivers its (possibly negative local) move and final button-up here
        // even after the pointer has left the old window rectangle. That makes
        // a one-event fast drag move to the drop point just like a slow one.
        let pointer_host = self.host.downgrade();
        let pointer_capture = gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let move_host = pointer_host.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture || !event.dragging() {
                        return;
                    }
                    if let Some(host) = move_host.upgrade() {
                        let origin = window.bounds().origin;
                        host.update(cx, |host, cx| {
                            host.overlay_mic_pointer_moved(event.position, origin, cx)
                        });
                    }
                });
                let up_host = pointer_host.clone();
                window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, _window, cx| {
                    if phase != gpui::DispatchPhase::Capture {
                        return;
                    }
                    if let Some(host) = up_host.upgrade() {
                        host.update(cx, |host, cx| host.overlay_mic_pointer_up(cx));
                    }
                });
            },
        );
        let root = div()
            .id("scribe-overlay-root")
            .size_full()
            .debug_selector(|| "scribe-overlay".into())
            .flex()
            .items_end()
            .justify_center()
            .pb(px(OVERLAY_CARD_BOTTOM_INSET))
            .child(pointer_capture);
        let idle_mic = matches!(mode, OverlayMode::IdleMic);
        if overlay_enabled && (mode.is_overlay_actionable() || idle_mic) {
            let card = if idle_mic {
                self.render_mic_button(true)
            } else if collapsed {
                self.render_mic_button(false)
            } else {
                self.render_result_card(&mode, result_text.as_deref())
            };
            return root.child(card);
        }
        let heading = mode.heading();
        let detail = mode.detail(partial.as_deref());
        let listening = matches!(mode, OverlayMode::Listening);
        let transcribing = matches!(mode, OverlayMode::Transcribing);
        let overlay_dictation_cancel =
            overlay_enabled && matches!(mode, OverlayMode::Preparing | OverlayMode::Listening);
        let local_final_cancel = transcribing && local_engine;
        let show_cancel = overlay_dictation_cancel || local_final_cancel;
        let error = matches!(mode, OverlayMode::Error { .. });
        let glyph_color = match &mode {
            OverlayMode::Listening | OverlayMode::Preparing => theme::accent_ink(),
            OverlayMode::Transcribing => transcribing_accent(),
            OverlayMode::OverlayResult => theme::accent_ink(),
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
        let detail_color = if error {
            theme::text()
        } else {
            theme::text_muted()
        };
        let card_height = if batch {
            OVERLAY_BATCH_CARD_HEIGHT
        } else {
            OVERLAY_CARD_HEIGHT
        };
        let card_width = if batch {
            if show_cancel {
                OVERLAY_BATCH_CANCEL_CARD_WIDTH
            } else {
                OVERLAY_BATCH_CARD_WIDTH
            }
        } else {
            OVERLAY_CARD_WIDTH
        };

        #[cfg(target_os = "linux")]
        let card_bg = theme::popup().opacity(OVERLAY_CARD_BG_OPACITY);
        #[cfg(not(target_os = "linux"))]
        let card_bg = theme::popup();
        let card = div()
            .w(px(card_width))
            .h(px(card_height))
            .debug_selector(|| "scribe-overlay-card".into())
            .px_4()
            .flex()
            .items_center()
            .overflow_hidden()
            .bg(card_bg)
            .border_1()
            .border_color(theme::line_strong())
            .rounded(px(10.))
            .shadow_lg();

        let heading = div()
            .debug_selector(|| "scribe-overlay-heading".into())
            .min_w_0()
            .text_size(px(theme::font_meta()))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if transcribing {
                transcribing_accent()
            } else {
                theme::accent_ink()
            })
            .flex_1()
            .child(heading);

        let meter_color = if transcribing {
            transcribing_accent()
        } else {
            theme::accent()
        };
        let bands = move || {
            div()
                .debug_selector(|| "scribe-overlay-bands".into())
                .flex()
                .flex_shrink_0()
                .items_end()
                .gap_0p5()
                .h(px(BAND_METER_HEIGHT))
                .children((0..BANDS).map(move |index| {
                    let band = band_levels[index].clamp(0.0, 1.0);
                    div()
                        .debug_selector(move || format!("scribe-overlay-band-{index}"))
                        .w(px(BAND_WIDTH))
                        .h(px(BAND_MIN_HEIGHT + BAND_MAX_HEIGHT * band))
                        .rounded_full()
                        .bg(if band > 0.03 {
                            meter_color
                        } else {
                            theme::line_strong()
                        })
                }))
        };
        let dots = move || {
            div()
                .debug_selector(|| "scribe-overlay-transcribing".into())
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .h(px(BAND_METER_HEIGHT))
                .children((0..TRANSCRIBING_DOT_COUNT).map(move |index| {
                    let level = band_levels[index * 2].clamp(0.0, 1.0);
                    div()
                        .debug_selector(move || format!("scribe-overlay-transcribing-dot-{index}"))
                        .size(px(TRANSCRIBING_DOT_SIZE))
                        .rounded_full()
                        .bg(transcribing_accent().opacity(0.2 + 0.8 * level))
                }))
        };

        let glyph = div()
            .debug_selector(|| "scribe-overlay-glyph".into())
            .flex_shrink_0()
            .flex()
            .items_center()
            .child(about::glyph(
                AppId::Scribe,
                px(theme::icon_small()),
                glyph_color,
            ));

        let body = if batch {
            // Batch mode has no live partial and no text at all: only the
            // microphone glyph and the 13-band meter remain. An overlay
            // dictation or local Transcribing pill adds the cancel X beside.
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .gap_3()
                .child(glyph)
                .child(bands())
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_3()
                .child(glyph)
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
                                .child(heading)
                                .when(listening, |row| row.child(bands()))
                                .when(transcribing, |row| row.child(dots())),
                        )
                        .child(
                            div()
                                .debug_selector(move || detail_selector.into())
                                .min_w_0()
                                .text_size(px(detail_size))
                                .text_color(detail_color)
                                .overflow_hidden()
                                .line_clamp(2)
                                .text_ellipsis()
                                .when(listening, |text| text.line_height(relative(1.2)))
                                .child(detail),
                        ),
                )
        };

        let cancel = if overlay_dictation_cancel {
            Some(self.render_cancel_button(
                "scribe-overlay-cancel-dictation",
                "Cancel dictation",
                theme::accent_ink(),
            ))
        } else if local_final_cancel {
            Some(self.render_cancel_button(
                "scribe-overlay-cancel-transcription",
                "Cancel transcription",
                transcribing_accent(),
            ))
        } else {
            None
        };
        let card = card.child(body);
        let card = if let Some(cancel) = cancel {
            card.gap_2().child(cancel)
        } else {
            card
        };
        root.child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcribing_uses_a_colour_distinct_from_the_listening_meter() {
        assert_eq!(transcribing_accent(), palette::PURPLE_BRIGHT);
        assert_ne!(
            transcribing_accent(),
            theme::accent(),
            "the listening accent and transcribing animation must not look alike"
        );
    }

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
            "the inset rounded card sits inside the transparent surround"
        );
        assert_eq!(
            OVERLAY_CARD_BOTTOM_INSET, 16.,
            "the card keeps its bottom inset inside the 520x124 surface"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_overlay_options_are_a_transparent_windows_tool_window() {
        let options = overlay_window_options().expect("the Windows overlay options are available");
        assert!(!options.focus, "the overlay must never ask for focus");
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Transparent,
            "Windows composites the transparent surround per pixel"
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
            (OVERLAY_WIDTH - 40., OVERLAY_HEIGHT - 32.),
            "the Windows card is the same inset rounded card as on Linux"
        );
    }

    #[test]
    fn the_batch_card_is_a_compact_glyph_and_band_pill() {
        const {
            assert!(
                OVERLAY_BATCH_CARD_HEIGHT < OVERLAY_CARD_HEIGHT,
                "the batch pill is shorter than the two-line live card"
            );
            assert!(
                OVERLAY_BATCH_CARD_WIDTH < OVERLAY_CARD_WIDTH,
                "the batch pill is narrower than the live card"
            );
            assert!(
                OVERLAY_BATCH_CARD_WIDTH >= 136.,
                "the batch pill still fits the glyph, gap, bands and padding"
            );
            assert!(
                OVERLAY_CARD_WIDTH == 480.,
                "the live card keeps its 480 px width"
            );
            assert!(BAND_WIDTH < 6., "the animation bars are narrower");
            assert!(
                BAND_METER_HEIGHT < 28.,
                "the animation meter is shorter than the old 28 px row"
            );
            assert!(
                BAND_MIN_HEIGHT + BAND_MAX_HEIGHT <= BAND_METER_HEIGHT,
                "the tallest band fits inside the meter"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_card_background_is_85_percent_opaque() {
        let background = theme::popup().opacity(OVERLAY_CARD_BG_OPACITY);
        assert!(
            (background.a - 0.85).abs() < 1.0e-6,
            "the Linux HUD background is 85% opaque, got {}",
            background.a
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
            (OverlayMode::OverlayResult, "Copied", 0),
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
        assert!(OverlayMode::IdleMic.is_visible());
        assert!(!OverlayMode::IdleMic.is_active());
        assert!(!OverlayMode::IdleMic.is_finished());
        assert!(!OverlayMode::IdleMic.is_overlay_actionable());
        assert_eq!(OverlayMode::IdleMic.heading(), "");
        assert_eq!(OverlayMode::IdleMic.detail(None), "");
        assert_eq!(OverlayMode::IdleMic.finished_duration(), None);
        assert!(!OverlayMode::Done.is_active());
        assert!(OverlayMode::Listening.is_active());
        assert!(OverlayMode::Done.is_finished());
        assert!(OverlayMode::OverlayResult.is_finished());
        assert!(OverlayMode::OverlayResult.is_overlay_actionable());
        assert_eq!(OverlayMode::OverlayResult.finished_duration(), None);
        assert_eq!(
            OverlayMode::OverlayResult.detail(None),
            "Transcript copied to the clipboard"
        );
    }

    #[test]
    fn overlay_layout_standard_result_and_microphone_bounds() {
        let standard = overlay_layout(&OverlayMode::Listening, false, false);
        assert_eq!(standard, OverlayLayout::STANDARD);
        assert!(!standard.interactive);
        assert_eq!(standard.window_size(), size(px(520.), px(124.)));
        assert_eq!(
            standard.card_bounds(),
            gpui::Bounds {
                origin: point(px(20.), px(16.)),
                size: size(px(480.), px(92.)),
            }
        );

        let result = overlay_layout(&OverlayMode::OverlayResult, true, false);
        assert_eq!(result, OverlayLayout::RESULT);
        assert!(result.interactive);
        assert_eq!(result.window_size(), size(px(520.), px(196.)));
        assert_eq!(result.card_bounds().size, size(px(480.), px(164.)));

        let mic = overlay_layout(&OverlayMode::OverlayResult, true, true);
        assert_eq!(mic, OverlayLayout::MIC);
        assert!(mic.interactive);
        assert_eq!(mic.window_size(), size(px(96.), px(96.)));
        assert_eq!(
            mic.card_bounds(),
            gpui::Bounds {
                origin: point(px(16.), px(16.)),
                size: size(px(64.), px(64.)),
            }
        );
        assert_eq!(mic.card_bounds().size.width, mic.card_bounds().size.height);

        // Overlay flags do not make another injection mode interactive.
        let normal = overlay_layout(&OverlayMode::OverlayResult, false, false);
        assert_eq!(normal, OverlayLayout::STANDARD);
        assert!(!normal.interactive);
        assert!(!OverlayMode::Listening.is_overlay_actionable());

        // A local Whisper Transcribing card becomes pointer-interactive for
        // its right-hand cancel X; cloud finalisation stays click-through.
        let local_final = overlay_layout_for(&OverlayMode::Transcribing, true, false, true);
        assert_eq!(local_final, OverlayLayout::DICTATION_CANCEL);
        assert!(local_final.interactive);
        assert_eq!(local_final.window_size(), size(px(520.), px(124.)));
        let cloud_final = overlay_layout_for(&OverlayMode::Transcribing, true, false, false);
        assert_eq!(cloud_final, OverlayLayout::STANDARD);
        assert!(!cloud_final.interactive);
        // Overlay-mode dictation is pointer-interactive for its cancel X with
        // either engine; the same active card outside overlay mode stays
        // click-through.
        for engine_local in [true, false] {
            for mode in [OverlayMode::Preparing, OverlayMode::Listening] {
                let overlay_dictation = overlay_layout_for(&mode, true, false, engine_local);
                assert_eq!(overlay_dictation, OverlayLayout::DICTATION_CANCEL);
                assert!(overlay_dictation.interactive);
                let clickthrough = overlay_layout_for(&mode, false, false, engine_local);
                assert_eq!(clickthrough, OverlayLayout::STANDARD);
                assert!(!clickthrough.interactive);
            }
        }

        // Selecting overlay injection maps the standby microphone even before
        // any finished card exists; other injection modes do not.
        let standby = overlay_layout(&OverlayMode::IdleMic, true, false);
        assert_eq!(standby, OverlayLayout::MIC);
        assert!(standby.interactive);
        let standby_inactive = overlay_layout(&OverlayMode::IdleMic, false, false);
        assert_eq!(standby_inactive, OverlayLayout::STANDARD);
        assert!(!standby_inactive.interactive);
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
