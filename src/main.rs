//! Warp Scribe — the GPUI application shell.
// no console window behind a packaged Windows exe; debug builds keep it for logs
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::ffi::OsStr;

use gpui::{AppContext as _, QuitMode};
use gpui_platform::application;
use warp_scribe::host::{AppEvent, Host, HostConfig, Launch};
use warp_scribe::overlay::OverlayPolicy;
use warp_scribe::{door, instance, logging, paths, theme};

/// Whether one launch argument asks for the support line. It takes an
/// `OsStr` so non-UTF-8 argv can never panic before the answer.
fn is_version_arg(arg: &OsStr) -> bool {
    arg == "--version" || arg == "-V"
}

fn main() {
    // The support contract answers before any lock, log, window or core starts.
    if std::env::args_os().skip(1).any(|arg| is_version_arg(&arg)) {
        println!("{}", warp_scribe::version_line());
        return;
    }

    let launch = Launch::parse(std::env::args_os().skip(1));
    let data_dir = paths::AppPaths::config_dir();

    // A live instance takes the launch. A normal second launch forwards
    // "open" and exits; a repeated `--background` launch (a second autostart
    // trigger) only checks the instance is alive and exits without opening a
    // window or starting a second core.
    if launch.background {
        if door::forward(&data_dir, door::cmd::PING) {
            return;
        }
    } else if door::forward(&data_dir, door::cmd::OPEN) {
        return;
    }

    // The door may not be bound yet, or a crashed run may have left a stale
    // endpoint. The lock keeps the data folder single-writer either way; the
    // kernel releases it however this process ends.
    let _instance = match instance::InstanceLock::acquire_in(&data_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            eprintln!("warp-scribe is already running; its door did not answer. Leaving it alone.");
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("warp-scribe could not take its instance lock: {error}");
            std::process::exit(1);
        }
    };

    let _log_guard = logging::initialize();
    // crashes reach the rolling log
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));

    let overlay_policy = OverlayPolicy::detect();
    let (events_tx, events_rx) = std::sync::mpsc::channel::<AppEvent>();

    application()
        // The tray app outlives its last window: only Host::quit exits, and
        // that path stops capture (later), flushes state, drops the door and
        // the tray, then calls App::quit.
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut gpui::App| {
            warpui_kit_core::bootstrap::init(cx, None, false, theme::apply_kit_theme);

            let config = HostConfig {
                data_dir,
                launch,
                overlay_policy,
                events_tx,
                events_rx,
                start_tray: true,
            };
            let host = cx.new(|cx| Host::new(config, cx));
            host.update(cx, |host, cx| host.start(cx));
        });
}
