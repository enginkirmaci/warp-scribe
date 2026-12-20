//! warp-scribe-core — the headless dictation core.
//!
//! This crate owns settings and the key store, the Scribe provider, audio
//! capture and the private spool, input routing and the local controller. It
//! must never depend on GPUI or on the application library; the GUI host and
//! the console client both build on this boundary.

pub mod addon_install;
pub mod audio;
#[cfg(windows)]
pub mod audio_windows;
pub mod autostart;
pub mod control;
pub mod doctor;
pub mod door;
pub mod fcitx;
pub mod fillers;
pub mod history;
pub mod inject;
pub mod instance;
pub mod key;
pub mod media;
#[cfg(windows)]
mod media_windows;
pub mod notify;
pub mod onboarding;
pub mod paste_fallback;
pub mod paths;
pub mod provider;
pub mod recovery;
pub mod session;
pub mod settings;
pub mod shortcut;
pub mod snippet;
pub mod spool;
pub mod tones;
pub mod transcribe;
pub mod usage;
pub mod whisper;
#[cfg(windows)]
pub mod windows_input;
#[cfg(windows)]
pub mod windows_support;

/// The family support line:
/// `Warp Scribe 0.1.0 (1b7d006) · dev`.
///
/// The console client uses this function directly, so `warp-scribe-cli
/// --version` answers without touching the application library.
pub fn version_line() -> String {
    format!(
        "Warp Scribe {} ({}) · {}",
        env!("CARGO_PKG_VERSION"),
        env!("WARP_SUITE_COMMIT"),
        env!("WARP_SUITE_CHANNEL")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_follows_the_family_contract() {
        let line = version_line();
        assert!(line.starts_with("Warp Scribe "), "{line}");
        assert!(line.contains(" ("), "{line}");
        assert!(line.contains(") · "), "{line}");
    }
}
