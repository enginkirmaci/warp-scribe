//! Warp Scribe — the GPUI application shell.
// no console window behind a packaged Windows exe; debug builds keep it for logs
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::ffi::OsStr;
use std::path::PathBuf;

use gpui::{AppContext as _, QuitMode};
use gpui_platform::application;
use warp_scribe::host::{Host, HostConfig, HostEnvironment, HostEvent, Launch, MainSection};
use warp_scribe::overlay::OverlayPolicy;
use warp_scribe::{assets, core_link, logging, theme};
use warp_scribe_core::control::{self, ControlError, LiveStatus};
use warp_scribe_core::paths::{Env, Paths};
#[cfg(windows)]
use warp_scribe_core::windows_input::{RightAltHook, RightAltHookConfig, RightAltSignal};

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
    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("warp-scribe could not resolve its data folders: {error}");
            std::process::exit(1);
        }
    };

    // A live instance takes the launch before any lock, log, core or window:
    // a normal second launch forwards `open`, a repeated `--background`
    // autostart launch only pings; both exit without creating a second core.
    if launch.background {
        if warp_scribe_core::door::forward_ping(&paths.config_dir) {
            return;
        }
    } else if warp_scribe_core::door::forward_open(&paths.config_dir) {
        return;
    }

    let _log_guard = logging::initialize(&paths.logs_dir);
    // crashes reach the rolling log; a stale endpoint/lock is recovered by the
    // core's next start (the kernel releases the lock when this process ends)
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));

    // Lock-first prepare, then the production T17 session and the T19
    // controller/door/instance lock. prepare() takes the instance lock first,
    // then loads settings/history. A racing second launch fails here before it
    // can write settings or a history backup.
    let prepared = match control::prepare(&env) {
        Ok(prepared) => prepared,
        Err(ControlError::AlreadyRunning) => {
            // Lost the startup race to another instance: a normal launch may
            // still forward its open; a background launch returns quietly.
            if !launch.background && warp_scribe_core::door::forward_open_wait(&paths.config_dir) {
                return;
            }
            if launch.background {
                tracing::info!("another warp-scribe instance is already running");
                return;
            }
            eprintln!("warp-scribe is already running; leaving it alone.");
            std::process::exit(1);
        }
        Err(error) => {
            tracing::error!("warp-scribe could not prepare its core: {error}");
            eprintln!("warp-scribe: {error}");
            std::process::exit(1);
        }
    };
    for warning in &prepared.warnings {
        // Settings/history sentences only; never an API key.
        tracing::warn!("{warning}");
    }
    let core = match core_link::start_prepared(prepared, None, LiveStatus::default()) {
        Ok(core) => core,
        Err(ControlError::AlreadyRunning) => {
            // Lost the startup race to another instance: a normal launch may
            // still forward its open; a background launch returns quietly.
            if !launch.background && warp_scribe_core::door::forward_open_wait(&paths.config_dir) {
                return;
            }
            if launch.background {
                tracing::info!("another warp-scribe instance is already running");
                return;
            }
            eprintln!("warp-scribe is already running; leaving it alone.");
            std::process::exit(1);
        }
        Err(error) => {
            tracing::error!("warp-scribe could not start its core: {error}");
            eprintln!("warp-scribe: {error}");
            std::process::exit(1);
        }
    };

    let overlay_policy = OverlayPolicy::detect();
    let (events_tx, events_rx) = std::sync::mpsc::channel::<HostEvent>();
    // The built-in Windows input engine owns the global Right Alt chord
    // detection; callbacks only enqueue plain host events. The hook lives on
    // this stack until GPUI's explicit quit exits `run`, then its Drop joins
    // the hook thread and unhooks it. Linux keeps its owner-loaded Hyprland
    // binding calling the CLI and starts no in-process hook.
    #[cfg(windows)]
    let _keyboard_hook = {
        let events = events_tx.clone();
        match RightAltHook::start(RightAltHookConfig::default(), move |signal| {
            let event = match signal {
                RightAltSignal::Start => HostEvent::Start,
                RightAltSignal::Stop => HostEvent::Stop,
                RightAltSignal::Toggle => HostEvent::Toggle,
            };
            let _ = events.send(event);
        }) {
            Ok(hook) => {
                tracing::info!("global Right Alt input hook started");
                Some(hook)
            }
            Err(error) => {
                tracing::warn!("global Right Alt input hook unavailable: {error}");
                None
            }
        }
    };
    // Capture hooks, read once at launch (suite testing guide): select a page
    // and optionally open the About licence dialog. Unset is History.
    let initial_section =
        MainSection::from_capture_hook(std::env::var("WARP_SCRIBE_PAGE").ok().as_deref());
    let initial_license_open =
        std::env::var("WARP_SCRIBE_LICENSE").is_ok_and(|value| value.trim() == "1");
    let environment = HostEnvironment {
        env: env.clone(),
        paths: paths.clone(),
        executable: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("warp-scribe")),
    };

    application()
        .with_assets(assets::EmbedAssets::new())
        // The tray app outlives its last window: only Host::quit exits, and
        // that path stops capture, flushes state, drops the door and the tray,
        // then calls App::quit.
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut gpui::App| {
            warpui_kit_core::bootstrap::init(cx, None, false, theme::apply_kit_theme);

            let config = HostConfig {
                launch,
                overlay_policy,
                core: Box::new(core),
                events_tx,
                events_rx,
                start_tray: true,
                environment: Some(environment),
                initial_section,
                initial_license_open,
            };
            let host = cx.new(|cx| Host::new(config, cx));
            host.update(cx, |host, cx| {
                // Only the shipped GUI opts into the real per-user autostart
                // side effect; headless probes keep their scratch state away
                // from the owner's HKCU Run key.
                #[cfg(windows)]
                host.enable_system_autostart(true);
                // The panel operations (key verification, doctor, addon setup)
                // are production-only; headless probes inject their own fakes.
                host.set_panel_services(std::sync::Arc::new(
                    warp_scribe::panel::ProductionServices,
                ));
                host.start(cx);
            });
        });
}
