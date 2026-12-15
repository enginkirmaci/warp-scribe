//! Warp Scribe — the GPUI host library.
//!
//! `src/lib.rs` is the probe boundary (`tests/` build the real views); the
//! binary is a thin bootstrap over it. The headless dictation core lives in
//! `crates/warp-scribe-core`; the console client links that crate directly
//! and never imports this GPUI library.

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
