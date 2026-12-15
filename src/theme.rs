//! Warp Scribe's theme: the family palette, type and scale from
//! `warpui-kit-core`, re-exported under the app's `theme::` paths, plus the
//! kit mapping.
//!
//! The design rule is the suite's: app code holds no colour literal, no font
//! family and no font size. Anything a surface needs comes from the shared
//! `warpui_kit_core` readers here.

use warpui_kit_core::palette;

// every shared font step and colour constant stays reachable as `theme::X`
pub use warpui_kit_core::fonts::*;
pub use warpui_kit_core::shell::scaled;

/// Map the family palette onto gpui-kit's theme tokens. Called by
/// `bootstrap::init` before the first frame, and again after a palette or
/// text-size change.
pub fn apply_kit_theme(cx: &mut gpui::App) {
    let ramp = palette::current_ramp();
    warpui_kit_core::apply_kit_theme(
        // the accent follows the live palette: one switch moves surfaces and accent
        ramp.accent_colors(),
        &warpui_kit_core::fonts::active_tokens(),
        // no full-height rail in this probe: the window paints with the canvas
        ramp.base,
        cx,
    );
}

// The live palette reads through core's readers (they follow the ramp the
// settings page switches); these aliases are the app's own vocabulary.
pub use warpui_kit_core::palette::{
    accent, accent_hover, accent_ink, accent_soft, border_light, hairline, line_strong, on_accent,
    panel, popup, raised, surface, text, text_dim, text_muted, well, window_chrome,
};
