//! warp-scribe-cli — the console client of the running Warp Scribe core.
//!
//! This target deliberately links `warp-scribe-core` directly and never
//! imports the GPUI application library. It is a normal console-subsystem
//! binary on Windows (no `windows_subsystem` attribute).
//!
//! The lifecycle commands (`start`, `stop`, `toggle`, `status`, `quit`) talk
//! only to the loopback door of an already-running app; they never launch the
//! app. `addon status|install|uninstall` set up the user-owned fcitx5 addon
//! payload/loader through `warp-scribe-core`'s addon-install module.

use std::ffi::OsString;
use std::process::ExitCode;

use warp_scribe_core::addon_install::{
    self, AddonInstallError, AddonStatusReport, FileAction, FileActionKind, InstallOutcome,
    InstallPlan, LoaderRoute, UninstallOutcome,
};
use warp_scribe_core::door::{Command, DoorClient, DoorError, StatusSnapshot};
use warp_scribe_core::paths::{Env, Paths};

const PROGRAM: &str = "warp-scribe-cli";

const USAGE: &str = "\
Usage: warp-scribe-cli <command> [options]

Commands:
  start                    start a take in the running Warp Scribe
  stop                     stop the current take
  toggle                   start or stop the running Warp Scribe
  status [--json]          show the running app's status
  quit                     ask the running Warp Scribe to quit gracefully
  addon status [--json]    show fcitx5 addon install/loader/loaded status (read-only)
  addon install [--dry-run] [--json]
                           install the addon payload and user-owned loader route
  addon uninstall [--json] remove owned addon files and managed drop-in
  --help, -h               show this help
  --version, -V            print the support line and exit

The lifecycle commands never launch the app: with no running Warp Scribe they
exit 1 with `Warp Scribe is not running`. `status --json` prints the door's
status snapshot as one JSON object; the human form names the live
capability/fallback state.

Addon commands write only user-owned files (under ~/.warp, ~/.local/share and
~/.config or their XDG overrides); they never write system directories, never
restart fcitx5, and print every file action plus manual fallback/restart steps.
";

const ADDON_USAGE: &str = "\
Usage: warp-scribe-cli addon <status|install|uninstall> [options]

  addon status [--json]
      Read-only report of installed files, loader route/drop-in, fcitx5
      process/loaded state, restart-needed and manual fallback steps.
  addon install [--dry-run] [--json]
      Install the payload into user-owned locations and, when a user-owned
      systemd route is discovered, its drop-in. Idempotent. --dry-run uses the
      core plan without writing. Never restarts fcitx5 and never writes a
      system directory.
  addon uninstall [--json]
      Remove only Warp Scribe's owned files and managed drop-ins; never
      restarts fcitx5 and never writes a system directory.
";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();

    // The support line answers before core paths, a door lookup or any state.
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("{}", warp_scribe_core::version_line());
        return ExitCode::SUCCESS;
    }

    let Some(first) = args.first() else {
        return usage_error(None);
    };
    let Some(first) = first.to_str() else {
        return usage_error(Some("command is not valid UTF-8"));
    };
    if matches!(first, "--help" | "-h" | "help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let rest = match strings(&args[1..]) {
        Ok(rest) => rest,
        Err(error) => return usage_error(Some(&error)),
    };

    match first {
        "start" => lifecycle(Command::Start, &rest),
        "stop" => lifecycle(Command::Stop, &rest),
        "toggle" => lifecycle(Command::Toggle, &rest),
        "quit" => lifecycle(Command::Quit, &rest),
        "status" => status_command(&rest),
        "addon" => addon_command(&rest),
        other => usage_error(Some(&format!("unknown command `{other}`"))),
    }
}

fn strings(args: &[OsString]) -> Result<Vec<String>, String> {
    args.iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "argument is not valid UTF-8".to_string())
        })
        .collect()
}

fn usage_error(message: Option<&str>) -> ExitCode {
    if let Some(message) = message {
        eprintln!("{PROGRAM}: {message}");
    }
    eprint!("{USAGE}");
    ExitCode::from(2)
}

fn addon_usage_error(message: Option<&str>) -> ExitCode {
    if let Some(message) = message {
        eprintln!("{PROGRAM}: {message}");
    }
    eprint!("{ADDON_USAGE}");
    ExitCode::from(2)
}

fn lifecycle(command: Command, rest: &[String]) -> ExitCode {
    if let Some(extra) = rest.first() {
        return usage_error(Some(&format!(
            "unexpected argument `{extra}` for {}",
            command.as_str()
        )));
    }
    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let client = match DoorClient::from_paths(&paths) {
        Ok(client) => client,
        Err(DoorError::NotRunning) => {
            // Hold commands and queries never launch the app.
            eprintln!("Warp Scribe is not running");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    match client.request(command, None) {
        Ok(response) if response.ok => {
            if let Some(note) = &response.note {
                // A successful command may carry a warning (e.g. quit with a
                // stop error); report it once without touching stdout/JSON.
                eprintln!("{PROGRAM}: {note}");
            }
            if command == Command::Status {
                let Some(status) = &response.status else {
                    eprintln!("{PROGRAM}: the door response carried no status snapshot");
                    return ExitCode::FAILURE;
                };
                match render_status(status, false) {
                    Ok(text) => println!("{text}"),
                    Err(error) => {
                        eprintln!("{PROGRAM}: {error}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Ok(response) => {
            // Report exactly once. Only `status` intentionally prints a
            // transcript (as part of its snapshot); errors never do.
            eprintln!(
                "{PROGRAM}: {}",
                response
                    .error
                    .unwrap_or_else(|| "the running Warp Scribe refused the command".to_string())
            );
            ExitCode::FAILURE
        }
        Err(DoorError::NotRunning) => {
            eprintln!("Warp Scribe is not running");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn status_command(rest: &[String]) -> ExitCode {
    let mut json = false;
    for arg in rest {
        match arg.as_str() {
            "--json" if !json => json = true,
            other => {
                return usage_error(Some(&format!("unknown status argument `{other}`")));
            }
        }
    }
    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let client = match DoorClient::from_paths(&paths) {
        Ok(client) => client,
        Err(DoorError::NotRunning) => {
            eprintln!("Warp Scribe is not running");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    match client.status() {
        Ok(response) if response.ok => {
            let Some(status) = &response.status else {
                eprintln!("{PROGRAM}: the door response carried no status snapshot");
                return ExitCode::FAILURE;
            };
            if let Some(note) = &response.note {
                eprintln!("{PROGRAM}: {note}");
            }
            match render_status(status, json) {
                Ok(text) => {
                    println!("{text}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("{PROGRAM}: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(response) => {
            eprintln!(
                "{PROGRAM}: {}",
                response
                    .error
                    .unwrap_or_else(|| "the running Warp Scribe refused the command".to_string())
            );
            ExitCode::FAILURE
        }
        Err(DoorError::NotRunning) => {
            eprintln!("Warp Scribe is not running");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn render_status(status: &StatusSnapshot, json: bool) -> Result<String, String> {
    if json {
        // One machine-readable object mirroring the core snapshot contract.
        return serde_json::to_string(status)
            .map_err(|error| format!("cannot encode the status as JSON: {error}"));
    }
    let live = &status.live;
    let fallback = live.fallback_reason.as_deref().unwrap_or("none");
    let live_state = match &live.fallback_reason {
        Some(reason) => format!("fallback ({reason})"),
        None if live.addon_loaded && live.probe_ok => "live".to_string(),
        None if !live.addon_loaded => "unavailable (addon not loaded)".to_string(),
        None => "fallback (focus probe failed)".to_string(),
    };
    let mut lines = vec![
        format!("phase: {}", status.phase),
        format!("elapsed: {:.1}s", status.elapsed_ms as f64 / 1000.0),
        format!(
            "phase elapsed: {:.1}s",
            status.phase_elapsed_ms as f64 / 1000.0
        ),
        format!("model: {}", status.model),
        format!(
            "live: addon_loaded={} probe_ok={} fallback_reason={fallback}",
            live.addon_loaded, live.probe_ok
        ),
        format!("live state: {live_state}"),
    ];
    if let Some(error) = &status.last_error {
        lines.push(format!("last error: {error}"));
    }
    if let Some(transcript) = &status.last_transcript {
        // Intentional status field (same as the JSON snapshot); never an error.
        lines.push(format!("last transcript: {transcript}"));
    }
    if let Some(spool) = &status.spool {
        lines.push(format!("spool: {spool}"));
    }
    Ok(lines.join("\n"))
}

fn addon_command(rest: &[String]) -> ExitCode {
    let Some(subcommand) = rest.first() else {
        return addon_usage_error(None);
    };
    if matches!(subcommand.as_str(), "--help" | "-h" | "help") {
        print!("{ADDON_USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = &rest[1..];
    let env = Env::from_process();
    match subcommand.as_str() {
        "status" => match parse_addon_flags(args, false) {
            Ok(flags) => addon_status(&env, flags),
            Err(error) => addon_usage_error(Some(&error)),
        },
        "install" => match parse_addon_flags(args, true) {
            Ok(flags) => addon_install(&env, flags),
            Err(error) => addon_usage_error(Some(&error)),
        },
        "uninstall" => match parse_addon_flags(args, false) {
            Ok(flags) => addon_uninstall(&env, flags),
            Err(error) => addon_usage_error(Some(&error)),
        },
        other => addon_usage_error(Some(&format!("unknown addon command `{other}`"))),
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct AddonFlags {
    json: bool,
    dry_run: bool,
}

fn parse_addon_flags(args: &[String], allow_dry_run: bool) -> Result<AddonFlags, String> {
    let mut flags = AddonFlags::default();
    for arg in args {
        match arg.as_str() {
            "--json" => flags.json = true,
            "--dry-run" if allow_dry_run => flags.dry_run = true,
            other => return Err(format!("unknown addon argument `{other}`")),
        }
    }
    Ok(flags)
}

fn addon_status(env: &Env, flags: AddonFlags) -> ExitCode {
    match addon_install::status(env) {
        Ok(report) => print_addon_result(&report, flags.json),
        Err(error) => addon_error(&error),
    }
}

fn addon_install(env: &Env, flags: AddonFlags) -> ExitCode {
    if flags.dry_run {
        return match addon_install::plan(env) {
            Ok(plan) => print_addon_result(&plan, flags.json),
            Err(error) => addon_error(&error),
        };
    }
    match addon_install::install(env) {
        Ok(outcome) => print_addon_result(&outcome, flags.json),
        Err(error) => addon_error(&error),
    }
}

fn addon_uninstall(env: &Env, flags: AddonFlags) -> ExitCode {
    match addon_install::uninstall(env) {
        Ok(outcome) => print_addon_result(&outcome, flags.json),
        Err(error) => addon_error(&error),
    }
}

fn addon_error(error: &AddonInstallError) -> ExitCode {
    eprintln!("{PROGRAM}: {error}");
    ExitCode::FAILURE
}

/// Print a human report or its exact serde JSON form. All addon reports are
/// serializable and contain only paths/state, never key or transcript data.
fn print_addon_result<T: serde::Serialize + HumanReport>(value: &T, json: bool) -> ExitCode {
    if json {
        match serde_json::to_string(value) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{PROGRAM}: cannot encode the addon report as JSON: {error}");
                ExitCode::FAILURE
            }
        }
    } else {
        println!("{}", value.human_report());
        ExitCode::SUCCESS
    }
}

trait HumanReport {
    fn human_report(&self) -> String;
}

impl HumanReport for AddonStatusReport {
    fn human_report(&self) -> String {
        let mut lines = vec![
            format!(
                "addon: {}",
                if self.installed {
                    "installed"
                } else {
                    "not installed"
                }
            ),
            format!(
                "library: {} — {}",
                yes_no_path(self.library_installed),
                self.library_path.display()
            ),
            format!(
                "fcitx5 addon conf: {} — {}",
                yes_no_path(self.conf_installed),
                self.addon_conf_path.display()
            ),
            format!(
                "payload conf: {} — {}",
                yes_no_path(self.payload_conf_installed),
                self.payload_dir.join("warp_scribe_commit.conf").display()
            ),
            format!("loader route: {}", render_route(&self.route)),
        ];
        if let Some(value) = &self.loader_value {
            lines.push(format!("loader FCITX_ADDON_DIRS: {value}"));
        }
        lines.push(format!(
            "drop-in: installed={} configured={} path={}",
            self.drop_in_installed,
            self.loader_configured,
            self.drop_in_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "none".to_string())
        ));
        lines.push(format!(
            "fcitx5: {}",
            self.fcitx5_pid
                .map(|pid| format!("running (pid {pid})"))
                .unwrap_or_else(|| "not running".to_string())
        ));
        lines.push(format!("loaded: {}", self.loaded));
        lines.push(format!("restart needed: {}", self.restart_needed));
        if !self.notes.is_empty() {
            lines.push("notes:".to_string());
            lines.extend(self.notes.iter().map(|note| format!("  - {note}")));
        }
        if !self.manual_steps.is_empty() {
            lines.push("manual fallback/restart steps:".to_string());
            lines.extend(self.manual_steps.iter().map(|step| format!("  {step}")));
        }
        lines.join("\n")
    }
}

impl HumanReport for InstallPlan {
    fn human_report(&self) -> String {
        let mut lines = vec![
            "addon install plan (dry run; nothing was written)".to_string(),
            format!(
                "payload: {} ({})",
                self.payload.dir.display(),
                self.payload.source
            ),
            format!("loader route: {}", render_route(&self.route)),
        ];
        if let Some(value) = &self.loader_value {
            lines.push(format!("loader FCITX_ADDON_DIRS: {value}"));
        }
        lines.push("actions:".to_string());
        lines.extend(self.actions.iter().map(render_action));
        if !self.fallback.is_empty() {
            lines.push("manual fallback/restart steps:".to_string());
            lines.extend(self.fallback.iter().map(|step| format!("  {step}")));
        }
        lines.join("\n")
    }
}

impl HumanReport for InstallOutcome {
    fn human_report(&self) -> String {
        let mut lines = vec![
            format!(
                "addon install: {}",
                if self.changed { "changed" } else { "unchanged" }
            ),
            format!(
                "payload: {} ({})",
                self.plan.payload.dir.display(),
                self.plan.payload.source
            ),
            format!("loader route: {}", render_route(&self.route)),
        ];
        if let Some(value) = &self.status.loader_value {
            lines.push(format!("loader FCITX_ADDON_DIRS: {value}"));
        }
        lines.push("actions:".to_string());
        lines.extend(self.actions.iter().map(render_action));
        lines.push(format!("changed: {}", self.changed));
        lines.push(format!(
            "daemon-reload: {}",
            render_daemon_reload(self.daemon_reloaded, self.daemon_reload_error.as_deref())
        ));
        lines.push(self.status.human_report());
        lines.join("\n")
    }
}

impl HumanReport for UninstallOutcome {
    fn human_report(&self) -> String {
        let mut lines = vec![
            format!(
                "addon uninstall: {}",
                if self.changed { "changed" } else { "unchanged" }
            ),
            "actions:".to_string(),
        ];
        lines.extend(self.actions.iter().map(render_action));
        lines.push(format!("changed: {}", self.changed));
        lines.push(format!(
            "daemon-reload: {}",
            render_daemon_reload(self.daemon_reloaded, self.daemon_reload_error.as_deref())
        ));
        lines.join("\n")
    }
}

fn yes_no_path(present: bool) -> &'static str {
    if present { "installed" } else { "missing" }
}

fn render_route(route: &LoaderRoute) -> String {
    match route {
        LoaderRoute::SystemdUser { unit, pid, .. } => {
            format!("systemd user unit {unit} (fcitx5 pid {pid})")
        }
        LoaderRoute::Unavailable { reason } => format!("unavailable ({reason})"),
    }
}

fn render_daemon_reload(reloaded: bool, error: Option<&str>) -> String {
    if let Some(error) = error {
        format!("failed ({error})")
    } else if reloaded {
        "ran".to_string()
    } else {
        "not needed".to_string()
    }
}

fn action_kind(kind: FileActionKind) -> &'static str {
    match kind {
        FileActionKind::Create => "create",
        FileActionKind::Update => "update",
        FileActionKind::Unchanged => "unchanged",
        FileActionKind::Remove => "remove",
        FileActionKind::Missing => "missing",
    }
}

fn render_action(action: &FileAction) -> String {
    format!(
        "  {:<9} {} — {}",
        action_kind(action.action),
        action.path.display(),
        action.description
    )
}
