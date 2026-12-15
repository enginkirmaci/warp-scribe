//! Global per-user locations: the app's data folder and the suite's shared
//! logs folder.
//!
//! Everything the app owns lives under `~/.warp/scribe`; the suite shares one
//! `~/.warp/logs` with a per-app file prefix.

use std::path::PathBuf;
use warpui_kit_platform::paths;

/// The probe's own folders, resolved through the kit's per-user layout.
pub struct AppPaths;

impl AppPaths {
    /// `~/.warp/scribe` — settings, history, spool and the door endpoint in
    /// the real app; the T07 probe keeps its door endpoint here.
    pub fn config_dir() -> PathBuf {
        paths::app_dir("scribe")
    }

    /// `~/.warp/logs` — the suite's shared rolling log folder.
    pub fn logs_dir() -> PathBuf {
        paths::logs_dir()
    }
}
