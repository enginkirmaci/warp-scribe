//! The live overlay: a non-focusing Wayland layer-shell surface created per
//! take and removed when done.
//!
//! T21 keeps the T07 contract that the gate proved on this desktop: a
//! `WindowKind::LayerShell` window on the overlay layer, anchored to the
//! bottom edge only (horizontally centred, as wide as its card),
//! `KeyboardInteractivity::None`, `focus: false`, a transparent background,
//! no `cx.activate`, and an input region cleared right after creation so
//! pointer input passes through. Layer-shell options are creation-time in
//! this GPUI: there is no hide API, so "done" removes the window and the next
//! take creates a new one.
//!
//! T21's overlay is intentionally minimal (title + phase + live partial
//! text). T24 owns the full state language, the 13-band voice display, reduce
//! motion and the done/copied/no-speech/error cards.

use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::prelude::*;
use gpui::{
    Context, Entity, FontWeight, IntoElement, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, point, px, size,
};
use warp_scribe_core::session::Phase;

use crate::host::Host;
use crate::theme;

/// The layer-shell namespace, for compositor rules and for identifying the
/// surface in `hyprctl layers`.
pub const OVERLAY_NAMESPACE: &str = "warp-scribe-overlay";

/// The overlay's fixed footprint: a compact card centred at the bottom, small
/// enough that it does not span the screen.
pub const OVERLAY_WIDTH: f32 = 480.;
pub const OVERLAY_HEIGHT: f32 = 96.;
/// Gap between the overlay and the bottom screen edge.
pub const OVERLAY_BOTTOM_MARGIN: f32 = 40.;

/// Whether this session can create the non-focusing overlay, or why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayPolicy {
    /// Wayland: request `zwlr_layer_shell_v1`. If the compositor does not
    /// advertise it, window creation fails and the host records the reason;
    /// no focusable window is substituted.
    WaylandLayerShell,
    /// No overlay: the reason is logged and shown in the placeholder window.
    Disabled(String),
}

impl OverlayPolicy {
    /// Decide from the process environment. GPUI's Linux backend selects
    /// Wayland whenever `WAYLAND_DISPLAY` is non-empty and falls back to X11
    /// only when it is not, so this matches the backend GPUI will connect to.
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
        #[cfg(not(target_os = "linux"))]
        {
            Self::Disabled(
                "the live overlay is a Wayland layer-shell surface; it is not available on this platform".into(),
            )
        }
    }

    /// The reason the overlay is disabled, if it is.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::WaylandLayerShell => None,
            Self::Disabled(reason) => Some(reason),
        }
    }
}

/// The creation-time layer-shell options and window options for the overlay.
///
/// Returns `None` on platforms without the layer-shell window kind; the
/// policy already disables the overlay there.
#[cfg(target_os = "linux")]
pub fn overlay_window_options() -> Option<WindowOptions> {
    Some(WindowOptions {
        titlebar: None,
        // The surface is the card: 480x96 anchored to the bottom edge only.
        // With no left/right anchor the compositor centres it horizontally;
        // being narrow matters because a full-width layer surface would
        // swallow pointer input along the whole bottom edge.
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

#[cfg(not(target_os = "linux"))]
pub fn overlay_window_options() -> Option<WindowOptions> {
    None
}

/// The heading for a core phase in the minimal T21 overlay.
pub fn phase_heading(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "Ready",
        Phase::Connecting => "Preparing…",
        Phase::Recording => "Listening…",
        Phase::Finalising => "Transcribing…",
        Phase::Error => "Error",
    }
}

/// The overlay card. It reads the host's phase and live partial text; it has
/// no focusable elements and no input handlers.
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
        let (heading, detail) = {
            let host = self.host.read(cx);
            let phase = host.snapshot().phase;
            let heading = phase_heading(phase);
            let detail = host
                .partial()
                .filter(|text| !text.trim().is_empty())
                .map(|text| text.to_string())
                .unwrap_or_else(|| match phase {
                    Phase::Connecting => "Getting ready".into(),
                    Phase::Recording => "Speak now".into(),
                    Phase::Finalising => "Finishing the take".into(),
                    _ => "Warp Scribe".into(),
                });
            (heading, detail)
        };
        div()
            .size_full()
            .debug_selector(|| "scribe-overlay".into())
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(OVERLAY_WIDTH - 40.))
                    .h(px(OVERLAY_HEIGHT - 32.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(px(14.))
                    .bg(theme::popup())
                    .border_1()
                    .border_color(theme::line_strong())
                    .shadow_lg()
                    .child(
                        div()
                            .size(px(10.))
                            .flex_none()
                            .rounded_full()
                            .bg(theme::accent()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(theme::font_brand()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("Warp Scribe"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(theme::font_meta()))
                                            .text_color(theme::accent_ink())
                                            .child(heading),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_size(px(theme::font_meta()))
                                            .text_color(theme::text_muted())
                                            .child(detail),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn a_disabled_policy_carries_its_reason() {
        let policy = OverlayPolicy::Disabled("test reason".into());
        assert_eq!(policy.reason(), Some("test reason"));
        assert_eq!(OverlayPolicy::WaylandLayerShell.reason(), None);
    }

    #[test]
    fn phase_headings_cover_every_core_phase() {
        assert_eq!(phase_heading(Phase::Idle), "Ready");
        assert_eq!(phase_heading(Phase::Connecting), "Preparing…");
        assert_eq!(phase_heading(Phase::Recording), "Listening…");
        assert_eq!(phase_heading(Phase::Finalising), "Transcribing…");
        assert_eq!(phase_heading(Phase::Error), "Error");
    }
}
