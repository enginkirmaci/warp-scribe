//! Warp Scribe — the GPUI host library.
//!
//! `src/lib.rs` is the probe boundary (`tests/` build the real views); the
//! binary is a thin bootstrap over it. The headless dictation core lives in
//! `crates/warp-scribe-core`; the console client links that crate directly
//! and never imports this GPUI library.
//!
//! The modules under `host`, `tray`, `overlay`, `door` and `instance` are the
//! T07 surface probe: a throwaway host that proves the normal window, the
//! non-focusing layer-shell overlay, the `ksni` tray, `QuitMode::Explicit`,
//! close-to-tray and the second-launch forward on the real desktop. The
//! production tray/overlay host replaces them in T21–T24.

pub mod door;
pub mod host;
pub mod instance;
pub mod logging;
pub mod overlay;
pub mod paths;
pub mod theme;
pub mod tray;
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
