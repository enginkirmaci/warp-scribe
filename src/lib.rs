//! Warp Scribe — the GPUI host library.
//!
//! `src/lib.rs` is the probe boundary (`tests/` build the real views); the
//! binary is a thin bootstrap over it. The headless dictation core lives in
//! `crates/warp-scribe-core`; the console client links that crate directly
//! and never imports this GPUI library.
//!
//! T21 is the production walking-skeleton host: one retained app-level
//! [`host::Host`] owns the windows, the non-focusing layer-shell overlay, the
//! `ksni` tray link and the last core snapshot. It reaches the core (T19) only
//! through the narrow [`core_host::CoreBackend`] seam; the host never
//! constructs a session itself.

pub mod assets;
pub mod core_host;
pub mod core_link;
pub mod host;
pub mod hud;
pub mod logging;
pub mod overlay;
#[cfg(windows)]
pub mod overlay_windows;
pub mod panel;
pub mod theme;
pub mod tray;
pub mod tray_icon;
#[cfg(windows)]
pub mod tray_windows;
pub mod ui;

/// The support line shared with `warp-scribe-cli --version`.
pub fn version_line() -> String {
    warp_scribe_core::version_line()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_and_core_report_the_same_support_line() {
        assert_eq!(version_line(), warp_scribe_core::version_line());
    }
}
