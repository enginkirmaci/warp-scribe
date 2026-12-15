//! File logging: readable lines into a daily-rolling file under the suite's
//! shared `~/.warp/logs`. Best effort — an unwritable home keeps stderr
//! logging.

use std::path::Path;

/// Start the tracing subscriber; hold the returned guard for the process
/// lifetime so the rolling file stays open. The logs folder comes from the
/// core's resolved `Paths::logs_dir`.
pub fn initialize(logs_dir: &Path) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    warpui_kit_platform::logging::init(logs_dir, "warpscribe-")
}
