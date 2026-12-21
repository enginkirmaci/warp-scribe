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
//! `doctor` and `verify-key` are standalone read-only diagnostics/key checks
//! from `warp-scribe-core`'s doctor module; they never start the app.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::process::ExitCode;
#[cfg(not(windows))]
use std::time::Duration;

use warp_scribe_core::addon_install::{
    self, AddonInstallError, AddonStatusReport, FileAction, FileActionKind, InstallOutcome,
    InstallPlan, LoaderRoute, UninstallOutcome,
};
use warp_scribe_core::doctor::{self, VerifyKeyOutcome};
use warp_scribe_core::door::{Command, DoorClient, DoorError, StatusSnapshot};
use warp_scribe_core::history::{self, History};
#[cfg(windows)]
use warp_scribe_core::inject::PasteSink as _;
#[cfg(not(windows))]
use warp_scribe_core::inject::WaylandClipboard;
use warp_scribe_core::key;
use warp_scribe_core::media::{self, Hold, TICKET_VERSION, Ticket};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::provider;
#[cfg(not(windows))]
use warp_scribe_core::settings::ClipboardMode;
use warp_scribe_core::settings::{self, Settings, SettingsSnapshot};
use warp_scribe_core::transcribe;
use warp_scribe_core::usage;
#[cfg(windows)]
use warp_scribe_core::windows_input::WindowsClipboard;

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
  doctor [--json] [--online]
                           read-only diagnostics; --online verifies the key
                           with a realtime handshake and no audio
  verify-key               verify the current key by realtime handshake
                           (prints `valid` or the reason; no audio is uploaded)
  config path|check        show the new file paths or check settings/key (read-only)
  history [--json] [--limit N]
                           list history, newest first (default limit 20; 0 = all)
  history search <text> [--json] [--limit N]
                           Turkish-lenient search, newest first
  history clear [--yes]    app-required: count entries; --yes clears them
  usage [--json]           dictation totals this month (UTC) and all time
  copy-last [--id <entry>] copy the newest (or selected) history text to the clipboard
  paste-last [--id <entry>]
                           app-required: re-paste one history entry once; falls back to copy
  media [status] [--json]  show the players held by the media pause ticket (read-only)
  media resume             give held players back; works with the app stopped
  transcribe --file <wav> [--mode batch|realtime] [--json] [--events] [--pace realtime|none]
                           transcribe a WAV with the selected engine (standalone)
  settings [--json] | settings get [--json] | settings set <key> <value> ...
                           app-required: read or validate/apply settings through the running app
  retry-last               app-required: retry the newest failed recording once
  --help, -h               show this help
  --version, -V            print the support line and exit

The lifecycle commands never launch the app: with no running Warp Scribe they
exit 1 with `Warp Scribe is not running`. There is no `daemon` command: the
tray app owns the core, and `quit` asks it to exit gracefully. `status --json`
prints the door's status snapshot as one JSON object; the human form names the
live capability/fallback state and any held players.

Addon commands are Linux-only (Windows returns a clear unsupported result).
They write only user-owned files (under ~/.warp, ~/.local/share and
~/.config or their XDG overrides); they never write system directories, never
restart fcitx5, and print every file action plus manual fallback/restart steps.
`doctor` is read-only and never starts the app; `verify-key` and
`doctor --online` use a network handshake that uploads no audio.
The standalone config/history/usage/copy-last/media/transcribe commands never
launch or require the running GUI. App-required commands (`history clear`,
`paste-last`, `settings`, `retry-last` and the lifecycle verbs) talk only to
the running app's door and never launch it; see each command's `--help` for
flags.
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

const CONFIG_USAGE: &str = "\
Usage: warp-scribe-cli config path|check

  config path    print the new Warp Scribe file paths (never the key value)
  config check   parse settings, report sanitization/key-source warnings and
                 whether a key is present; never prints the key; exit 1 on a
                 settings parse error, exit 0 with `key: missing` if only the
                 key is absent";

const HISTORY_USAGE: &str = "\
Usage: warp-scribe-cli history [--json] [--limit N]
       warp-scribe-cli history search <text> [--json] [--limit N]
       warp-scribe-cli history clear [--yes]

Read the versioned history file without the running app. Newest first; the
default limit is 20 and --limit 0 shows every entry. Search is case-insensitive
and Turkish-lenient (İ/ı/I/i). JSON is a pretty array of history entries.
App-required `history clear` talks to the running app through its door and
never launches it: without --yes it reports the exact entry count and exits 0;
with --yes it clears the history and prints `history cleared`. Only --yes is
accepted after `clear` (the global --json flag is accepted and ignored); any
other flag or extra argument is a usage error and never clears. The CLI never
removes the history file itself.";

const USAGE_USAGE: &str = "\
Usage: warp-scribe-cli usage [--json]

Dictation totals this month (UTC) and all time, measured from the local
history file. No network call and no key.";

#[cfg(not(windows))]
const COPY_LAST_USAGE: &str = "\
Usage: warp-scribe-cli copy-last [--id <entry>]

Copy the newest history entry, or the selected `--id` entry from
`warp-scribe-cli history --json`, to the Wayland clipboard with `wl-copy`.
Standalone: the app does not need to be running.";

#[cfg(windows)]
const COPY_LAST_USAGE: &str = "\
Usage: warp-scribe-cli copy-last [--id <entry>]

Copy the newest history entry, or the selected `--id` entry from
`warp-scribe-cli history --json`, to the Windows clipboard as Unicode text
(CF_UNICODETEXT only). Standalone: the app does not need to be running.";

#[cfg(not(windows))]
const PASTE_LAST_USAGE: &str = "\
Usage: warp-scribe-cli paste-last [--id <entry>]

Re-paste the newest history entry, or the selected id from
`warp-scribe-cli history --json`, through the running Warp Scribe
(app-required; this command never launches it). The core verifies the external
target with a live fcitx focus token, inserts once, and otherwise copies the
text to the clipboard with a clear message. It never prints the transcript.
Missing/empty --id is a usage error (exit 2); no entry, an empty entry, a busy
take or a failed paste reports a clear error and exits 1.";

#[cfg(windows)]
const PASTE_LAST_USAGE: &str = "\
Usage: warp-scribe-cli paste-last [--id <entry>]

Re-paste the newest history entry, or the selected id from
`warp-scribe-cli history --json`, through the running Warp Scribe
(app-required; this command never launches it). The app re-verifies the
external foreground target and inserts once with guarded Unicode SendInput;
elevated/UIPI/secure-desktop or own windows are refused, and a refusal copies
the text to the clipboard once with a clear message. It never prints the
transcript. Missing/empty --id is a usage error (exit 2); no entry, an empty
entry, a busy take or a failed paste reports a clear error and exits 1.";

#[cfg(not(windows))]
const MEDIA_USAGE: &str = "\
Usage: warp-scribe-cli media [status] [--json]
       warp-scribe-cli media resume

  status  show the players still recorded in the passive MPRIS ticket,
          read-only (missing or unreadable ticket is an empty success)
  resume  give the held players back and retire the ticket; works with the
          app stopped (the app also recovers crash tickets at start)";

#[cfg(windows)]
const MEDIA_USAGE: &str = "\
Usage: warp-scribe-cli media [status] [--json]
       warp-scribe-cli media resume

  status  show the players still recorded in the passive media pause ticket,
          read-only (missing or unreadable ticket is an empty success)
  resume  give the recorded players back and retire the ticket; works with
          the app stopped (the app also recovers crash tickets at start)

Windows pauses/resumes only players that expose reliable SMTC controls; it
never changes device volume. The ticket is shared with the Windows backend.";

const SETTINGS_USAGE: &str = "\
Usage: warp-scribe-cli settings [--json]
       warp-scribe-cli settings get [--json]
       warp-scribe-cli settings set <key> <value> [<key> <value> ...] [--json]

Read or change settings through the running Warp Scribe (the app must be
running; this command never launches it). `settings` and `settings get` print
the full settings snapshot; `settings set` validates, writes atomically and
applies live. `--json` prints the snapshot as one JSON object.

Keys (40): engine, fallback_to_local, dictation_mode, batch_no_verbatim,
batch_numbers_format, batch_tag_audio_events, model, language,
whisper_language, whisper_model, whisper_threads, whisper_beam,
whisper_adaptive_audio_ctx, whisper_device, commit,
vad_silence_threshold_secs, keyterms, filter_background_audio, multilang_mode,
secondary_languages, keepalive_interval_ms, reconnect_context, inject,
live_preedit, hold_live, commit_timeout_ms, clipboard, paste_settle_ms,
show_popup, overlay_collapse_secs, tones, pause_media, max_session_secs, history,
history_retention_days, history_retention_entries, start_at_login,
close_to_tray, reduce_motion, shortcut.

`keyterms` and `secondary_languages` take comma-separated lists. `osd` was
renamed `show_popup`; `keep_audio` and `key_file` are not settings. Only
`keyterms` can change during a take; other edits are refused until it ends.
`dictation_mode` is `live` (default) or `batch`; batch records the whole take
and transcribes it once after stop. `batch_numbers_format` is `digits`
(default) or `words`; `batch_no_verbatim` defaults to true and
`batch_tag_audio_events` to false.
Local Whisper tuning applies to the next take: `whisper_model` is
`medium_q8_0` (default), `medium_q5_0`, `large_v3_turbo_q5_0` or `small_q8_0`;
`whisper_threads` is `auto` (default) or 1-16; `whisper_beam` is 1-8
(default 5); `whisper_adaptive_audio_ctx` is a boolean (default false);
`whisper_device` is `cpu` (default) or `vulkan` when built with the Vulkan
backend. For a slow 15 W U-series laptop the recommended performance
settings are 6-8 threads, beam 1-2, the adaptive encoder window on, and a
smaller model such as medium_q5_0 or small_q8_0.
`shortcut` is a function/navigation key or modifiers plus one key
(`ctrl+shift+space`, `f9`); Windows uses RegisterHotKey and refuses `right-alt`
and Windows-key combinations.
The API key value is never printed: only whether a key is present.";

const RETRY_LAST_USAGE: &str = "\
Usage: warp-scribe-cli retry-last

Ask the running Warp Scribe to transcribe its newest failed recording once and
deliver it at most once (pressing again cannot double-paste). App-required:
missing app prints `Warp Scribe is not running` and exits 1. A success prints
the controller's safe summary (for example `No failed recording to retry.` or
the transcript destination) without the transcript text; a failure exits 1
with the next-step error.";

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
        "doctor" => doctor_command(&rest),
        "verify-key" => verify_key_command(&rest),
        "config" => config_command(&rest),
        "history" => history_command(&rest),
        "usage" => usage_command(&rest),
        "copy-last" => copy_last_command(&rest),
        "paste-last" => paste_last_command(&rest),
        "media" => media_command(&rest),
        "transcribe" => transcribe_command(&rest),
        "settings" => settings_command(&rest),
        "retry-last" => retry_last_command(&rest),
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

#[cfg_attr(windows, allow(dead_code))]
fn addon_usage_error(message: Option<&str>) -> ExitCode {
    if let Some(message) = message {
        eprintln!("{PROGRAM}: {message}");
    }
    eprint!("{ADDON_USAGE}");
    ExitCode::from(2)
}

fn doctor_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", doctor::USAGE);
        return ExitCode::SUCCESS;
    }
    let options = match doctor::parse_args(rest) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            eprintln!("{}", doctor::USAGE);
            return ExitCode::from(2);
        }
    };
    let report = doctor::run(&Env::from_process(), &options);
    print!("{}", report.render(options.json));
    ExitCode::from(report.exit_code())
}

fn verify_key_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", doctor::VERIFY_KEY_USAGE);
        return ExitCode::SUCCESS;
    }
    if let Some(extra) = rest.first() {
        eprintln!("{PROGRAM}: unexpected argument `{extra}` for verify-key");
        eprintln!("{}", doctor::VERIFY_KEY_USAGE);
        return ExitCode::from(2);
    }
    let report = doctor::run_verify_key(&Env::from_process());
    for warning in &report.warnings {
        eprintln!("{PROGRAM}: warning: {warning}");
    }
    match &report.outcome {
        VerifyKeyOutcome::Valid { .. } => {
            println!("{}", report.outcome.line());
            ExitCode::SUCCESS
        }
        VerifyKeyOutcome::Refused { .. } => {
            println!("{}", report.outcome.line());
            ExitCode::FAILURE
        }
        VerifyKeyOutcome::NoKey => {
            eprintln!(
                "{PROGRAM}: no ElevenLabs API key; set ELEVENLABS_API_KEY or save the key in ~/.warp/scribe/api-key (mode 600)"
            );
            ExitCode::FAILURE
        }
        VerifyKeyOutcome::Error(message) => {
            eprintln!("{PROGRAM}: {message}");
            ExitCode::FAILURE
        }
    }
}

fn current_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the async runtime: {error}"))
}

fn config_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{CONFIG_USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some(subcommand) = rest.first() else {
        eprintln!("{PROGRAM}: config needs `path` or `check`");
        eprintln!("{CONFIG_USAGE}");
        return ExitCode::from(2);
    };
    if rest.len() > 1 {
        eprintln!(
            "{PROGRAM}: unexpected argument `{}` for config {subcommand}",
            rest[1]
        );
        eprintln!("{CONFIG_USAGE}");
        return ExitCode::from(2);
    }
    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    match subcommand.as_str() {
        "path" => {
            println!("config={}", paths.settings_file.display());
            println!("key={}", paths.key_file.display());
            println!("history={}", paths.history_file.display());
            println!("recordings={}", paths.recordings_dir.display());
            println!("logs={}", paths.logs_dir.display());
            ExitCode::SUCCESS
        }
        "check" => config_check(&env, &paths),
        other => {
            eprintln!("{PROGRAM}: unknown config command `{other}`");
            eprintln!("{CONFIG_USAGE}");
            ExitCode::from(2)
        }
    }
}

fn config_check(env: &Env, paths: &Paths) -> ExitCode {
    let (settings, warnings) = match Settings::load(&paths.settings_file) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    for warning in &warnings {
        eprintln!("{PROGRAM}: warning: {warning}");
    }
    if let Err(error) = settings::validate_language(&settings.language) {
        eprintln!("{PROGRAM}: warning: {error}");
    }
    if let Err(error) = settings::validate_language(&settings.whisper_language) {
        eprintln!("{PROGRAM}: warning: whisper_language: {error}");
    }
    let loaded_key = key::load(paths, env);
    for warning in &loaded_key.warnings {
        eprintln!("{PROGRAM}: warning: {warning}");
    }
    println!("config: ok ({})", paths.settings_file.display());
    println!("engine: {}", settings.engine);
    match loaded_key.source_line() {
        Some(source) => println!("key: present ({source})"),
        None if settings.engine == warp_scribe_core::settings::Engine::Whisper => {
            println!("key: missing (not needed for the local Whisper engine)")
        }
        None => println!("key: missing"),
    }
    ExitCode::SUCCESS
}

fn history_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HISTORY_USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut rest: Vec<String> = rest.to_vec();
    let json = rest.iter().any(|arg| arg == "--json");
    rest.retain(|arg| arg != "--json");

    // `history clear` is app-required and accepts only --yes (plus the global
    // --json flag, which is ignored). Check it before parsing --limit so
    // `history clear --limit N` or `history --limit N clear` is rejected
    // instead of silently ignoring a flag docs say is unsupported.
    if rest.first().map(String::as_str) == Some("clear") {
        let mut yes = false;
        for arg in &rest[1..] {
            match arg.as_str() {
                "--yes" => yes = true,
                other => {
                    eprintln!("{PROGRAM}: unknown history argument `{other}`");
                    eprintln!("{HISTORY_USAGE}");
                    return ExitCode::from(2);
                }
            }
        }
        return history_clear_command(yes);
    }

    let mut limit = 20usize;
    let mut index = 0;
    while index < rest.len() {
        if rest[index] == "--limit" {
            let Some(value) = rest.get(index + 1) else {
                eprintln!("{PROGRAM}: --limit needs a number");
                return ExitCode::from(2);
            };
            limit = match value.parse() {
                Ok(value) => value,
                Err(_) => {
                    eprintln!("{PROGRAM}: --limit `{value}` is not a number");
                    return ExitCode::from(2);
                }
            };
            rest.drain(index..=index + 1);
            continue;
        }
        index += 1;
    }
    if rest.first().map(String::as_str) == Some("clear") {
        eprintln!("{PROGRAM}: history clear accepts only --yes");
        eprintln!("{HISTORY_USAGE}");
        return ExitCode::from(2);
    }

    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let (history, warnings) = History::open(&paths.history_file);
    for warning in warnings {
        eprintln!("{PROGRAM}: {warning}");
    }

    match rest.first().map(String::as_str) {
        Some("search") => {
            let query = rest[1..].join(" ");
            if query.trim().is_empty() {
                eprintln!("{PROGRAM}: history search needs a text");
                eprintln!("{HISTORY_USAGE}");
                return ExitCode::from(2);
            }
            let found = history.search(&query);
            print_entries(&found, limit, json);
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("{PROGRAM}: unknown history argument `{other}`");
            eprintln!("{HISTORY_USAGE}");
            ExitCode::from(2)
        }
        None => {
            let entries: Vec<&history::Entry> = history.entries().iter().rev().collect();
            print_entries(&entries, limit, json);
            ExitCode::SUCCESS
        }
    }
}

fn print_entries(entries: &[&history::Entry], limit: usize, json: bool) {
    let limit = if limit == 0 { entries.len() } else { limit };
    let selected: Vec<&history::Entry> = entries.iter().take(limit).copied().collect();
    if json {
        match serde_json::to_string_pretty(&selected) {
            Ok(text) => println!("{text}"),
            Err(error) => eprintln!("{PROGRAM}: cannot render the history: {error}"),
        }
        return;
    }
    if selected.is_empty() {
        println!("no dictations yet");
        return;
    }
    for entry in selected {
        println!("{}", history::render_line(entry));
    }
}

fn usage_command(rest: &[String]) -> ExitCode {
    let mut json = false;
    for arg in rest {
        match arg.as_str() {
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{USAGE_USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("{PROGRAM}: unknown usage argument `{other}`");
                eprintln!("{USAGE_USAGE}");
                return ExitCode::from(2);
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
    let (history, warnings) = History::open(&paths.history_file);
    for warning in warnings {
        eprintln!("{PROGRAM}: {warning}");
    }
    let report = usage::Report::from_entries(history.entries(), history::now_ms());
    if json {
        match report.to_json() {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("{PROGRAM}: cannot render the usage: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("{}", report.render());
    }
    ExitCode::SUCCESS
}

fn history_clear_command(yes: bool) -> ExitCode {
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
    match client.history_clear(yes) {
        Ok(response) if response.ok => {
            if yes {
                println!("{}", response.note.as_deref().unwrap_or("history cleared"));
                ExitCode::SUCCESS
            } else {
                let Some(count) = response.history_entries else {
                    eprintln!("{PROGRAM}: the door response carried no history entry count");
                    return ExitCode::FAILURE;
                };
                println!("This removes {count} history entries.");
                println!("Run `warp-scribe-cli history clear --yes` to confirm.");
                ExitCode::SUCCESS
            }
        }
        Ok(response) => {
            eprintln!(
                "{PROGRAM}: {}",
                response.error.unwrap_or_else(|| {
                    "the running Warp Scribe refused the history clear".to_string()
                })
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

fn paste_last_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{PASTE_LAST_USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut id: Option<String> = None;
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        if arg == "--id" {
            match iter.next() {
                Some(value) if !value.trim().is_empty() => id = Some(value.clone()),
                _ => {
                    eprintln!(
                        "{PROGRAM}: --id needs an entry id from `warp-scribe-cli history --json`"
                    );
                    return ExitCode::from(2);
                }
            }
        } else if let Some(value) = arg.strip_prefix("--id=") {
            if value.trim().is_empty() {
                eprintln!(
                    "{PROGRAM}: --id needs an entry id from `warp-scribe-cli history --json`"
                );
                return ExitCode::from(2);
            }
            id = Some(value.to_string());
        } else {
            eprintln!("{PROGRAM}: unknown argument `{arg}`");
            eprintln!("{PASTE_LAST_USAGE}");
            return ExitCode::from(2);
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
    match client.paste_last(id.as_deref()) {
        Ok(response) if response.ok => {
            if let Some(note) = &response.note {
                // Safe summary only: character count or clipboard fallback
                // reason; the transcript itself is never printed.
                println!("{note}");
            }
            ExitCode::SUCCESS
        }
        Ok(response) => {
            eprintln!(
                "{PROGRAM}: {}",
                response
                    .error
                    .unwrap_or_else(|| "the running Warp Scribe refused the paste".to_string())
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

fn copy_last_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{COPY_LAST_USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut id: Option<String> = None;
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        if arg == "--id" {
            match iter.next() {
                Some(value) if !value.trim().is_empty() => id = Some(value.clone()),
                _ => {
                    eprintln!(
                        "{PROGRAM}: --id needs an entry id from `warp-scribe-cli history --json`"
                    );
                    return ExitCode::from(2);
                }
            }
        } else if let Some(value) = arg.strip_prefix("--id=") {
            if value.trim().is_empty() {
                eprintln!(
                    "{PROGRAM}: --id needs an entry id from `warp-scribe-cli history --json`"
                );
                return ExitCode::from(2);
            }
            id = Some(value.to_string());
        } else {
            eprintln!("{PROGRAM}: unknown argument `{arg}`");
            eprintln!("{COPY_LAST_USAGE}");
            return ExitCode::from(2);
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
    let (history, warnings) = History::open(&paths.history_file);
    for warning in warnings {
        eprintln!("{PROGRAM}: {warning}");
    }
    let entry = match id.as_deref() {
        None => history.entries().last(),
        Some(id) => match history.entries().iter().rev().find(|entry| entry.id == id) {
            Some(entry) => Some(entry),
            None => {
                eprintln!("{PROGRAM}: no history entry with id `{id}`");
                return ExitCode::FAILURE;
            }
        },
    };
    let Some(entry) = entry else {
        eprintln!("{PROGRAM}: no transcript in the history yet");
        return ExitCode::FAILURE;
    };
    if entry.text.trim().is_empty() {
        eprintln!(
            "{PROGRAM}: history entry `{}` has no text to copy",
            entry.id
        );
        return ExitCode::FAILURE;
    }
    let runtime = match current_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(windows)]
    let copied = {
        let clipboard = WindowsClipboard::system();
        runtime.block_on(clipboard.copy(&entry.text))
    };
    #[cfg(not(windows))]
    let copied = {
        let clipboard = WaylandClipboard::new(ClipboardMode::Keep, Duration::ZERO);
        runtime.block_on(clipboard.copy_text(&entry.text))
    };
    match copied {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn media_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{MEDIA_USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut action: Option<&str> = None;
    let mut json = false;
    for arg in rest {
        match arg.as_str() {
            "status" | "resume" => {
                if action.is_some() {
                    eprintln!("{PROGRAM}: unexpected media argument `{arg}`");
                    eprintln!("{MEDIA_USAGE}");
                    return ExitCode::from(2);
                }
                action = Some(arg.as_str());
            }
            "--json" => json = true,
            other => {
                eprintln!("{PROGRAM}: unknown media argument `{other}`");
                eprintln!("{MEDIA_USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let action = action.unwrap_or("status");
    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            return ExitCode::FAILURE;
        }
    };
    if action == "resume" {
        // `--json` has no distinct shape for resume; accept it and print the
        // human result (the old CLI ignored trailing flags on resume).
        let runtime = match current_runtime() {
            Ok(runtime) => runtime,
            Err(error) => {
                eprintln!("{PROGRAM}: {error}");
                return ExitCode::FAILURE;
            }
        };
        let media = media::Media::new(&Settings::default(), &paths);
        if runtime.block_on(media.recover()) {
            println!("Media resumed.");
        } else {
            println!("Nothing was paused by Scribe.");
        }
        return ExitCode::SUCCESS;
    }

    let players = passive_ticket_players(&paths);
    if json {
        println!(
            "{}",
            serde_json::to_string(&players).unwrap_or_else(|_| "[]".to_string())
        );
        return ExitCode::SUCCESS;
    }
    if players.is_empty() {
        println!("Media: nothing paused by Scribe.");
    } else {
        for player in players {
            let mode = match player.hold {
                Hold::Paused => "paused",
                Hold::Muted { .. } => "muted",
            };
            match player.title {
                Some(title) => println!("{mode}: {} — {title}", player.identity),
                None => println!("{mode}: {}", player.identity),
            }
        }
    }
    ExitCode::SUCCESS
}

/// Read the passive media ticket without the destructive `Media::ticket()`
/// path: a missing, unreadable, corrupt or future-version ticket is an empty
/// success, and nothing is written or deleted by `media status`.
fn passive_ticket_players(paths: &Paths) -> Vec<media::HeldPlayer> {
    let Ok(text) = std::fs::read_to_string(&paths.media_pause_file) else {
        return Vec::new();
    };
    let Ok(ticket) = serde_json::from_str::<Ticket>(&text) else {
        return Vec::new();
    };
    if ticket.version != TICKET_VERSION {
        return Vec::new();
    }
    ticket.players
}

fn transcribe_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", transcribe::USAGE);
        return ExitCode::SUCCESS;
    }
    let options = match transcribe::parse_args(rest.to_vec()) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            eprintln!("{}", transcribe::USAGE);
            return ExitCode::from(2);
        }
    };
    let env = Env::from_process();
    let paths = match Paths::discover(&env) {
        Ok(paths) => paths,
        Err(error) => return transcribe_setup_failure(&options, error.to_string()),
    };
    let (settings, warnings) = match Settings::load(&paths.settings_file) {
        Ok(loaded) => loaded,
        Err(error) => return transcribe_setup_failure(&options, error.to_string()),
    };
    for warning in &warnings {
        eprintln!("{PROGRAM}: warning: {warning}");
    }
    let loaded_key = key::load(&paths, &env);
    for warning in &loaded_key.warnings {
        eprintln!("{PROGRAM}: warning: {warning}");
    }

    let mut events: Box<dyn io::Write> = if !options.events {
        Box::new(io::sink())
    } else if options.json {
        // Keep stdout parseable when both debugging events and JSON are asked for.
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    };
    let provider = provider::engine_provider(&paths);
    provider.set_whisper_language(Some(settings.whisper_language.clone()));
    provider.set_local_config(warp_scribe_core::whisper::WhisperConfig::from_settings(
        &settings,
    ));
    let result = transcribe::run_blocking(
        &options,
        &settings,
        &paths,
        loaded_key.key.as_ref(),
        &provider,
        events.as_mut(),
    );

    if options.json {
        println!("{}", result.output.to_json());
    } else if result.success {
        println!("{}", result.output.text);
    }
    if !result.success {
        if let Some(error) = &result.output.error {
            eprintln!("{PROGRAM}: {error}");
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Even a setup failure must leave `--json` parseable.
fn transcribe_setup_failure(options: &transcribe::Options, error: String) -> ExitCode {
    if options.json {
        let model = transcribe::requested_model(options, &Settings::default());
        let failed = transcribe::failure(model, 0.0, error.clone());
        println!("{}", failed.output.to_json());
    }
    eprintln!("{PROGRAM}: {error}");
    ExitCode::FAILURE
}

fn settings_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{SETTINGS_USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut rest = rest.to_vec();
    let json = rest.iter().any(|arg| arg == "--json");
    rest.retain(|arg| arg != "--json");

    enum Request {
        Get,
        Set(BTreeMap<String, String>),
    }
    let request = match rest.first().map(String::as_str) {
        None | Some("get") => {
            if rest.len() > 1 {
                eprintln!("{PROGRAM}: settings takes no arguments after `get`");
                eprintln!("{SETTINGS_USAGE}");
                return ExitCode::from(2);
            }
            Request::Get
        }
        Some("set") => {
            let pairs = &rest[1..];
            if pairs.is_empty() || !pairs.len().is_multiple_of(2) {
                eprintln!("{PROGRAM}: settings set needs key/value pairs");
                eprintln!("{SETTINGS_USAGE}");
                return ExitCode::from(2);
            }
            let mut changes = BTreeMap::new();
            for pair in pairs.chunks(2) {
                changes.insert(pair[0].clone(), pair[1].clone());
            }
            Request::Set(changes)
        }
        Some(other) => {
            eprintln!("{PROGRAM}: unknown settings argument `{other}`");
            eprintln!("{SETTINGS_USAGE}");
            return ExitCode::from(2);
        }
    };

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
    let response = match request {
        Request::Get => client.settings_get(),
        Request::Set(changes) => client.settings_set(changes),
    };
    match response {
        Ok(response) if response.ok => {
            let Some(settings) = &response.settings else {
                eprintln!("{PROGRAM}: the door response carried no settings snapshot");
                return ExitCode::FAILURE;
            };
            match render_settings(settings, json) {
                Ok(text) => println!("{text}"),
                Err(error) => {
                    eprintln!("{PROGRAM}: {error}");
                    return ExitCode::FAILURE;
                }
            }
            if let Some(note) = &response.note {
                eprintln!("{PROGRAM}: {note}");
            }
            ExitCode::SUCCESS
        }
        Ok(response) => {
            eprintln!(
                "{PROGRAM}: {}",
                response.error.unwrap_or_else(|| {
                    "the running Warp Scribe refused the settings request".to_string()
                })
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

/// Render the full settings snapshot (path + all schema fields + key presence,
/// never the key) for the CLI. JSON is one compact object with the same shape
/// as the door snapshot (flattened settings plus `path` and `key_present`).
fn render_settings(settings: &SettingsSnapshot, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string(settings)
            .map_err(|error| format!("cannot encode the settings as JSON: {error}"));
    }
    let s = &settings.settings;
    let list = |values: &[String]| {
        if values.is_empty() {
            "none".to_string()
        } else {
            values.join(", ")
        }
    };
    let window = match s.window_box {
        Some(window_box) => format!(
            "x={} y={} w={} h={}",
            window_box.x, window_box.y, window_box.w, window_box.h
        ),
        None => "none".to_string(),
    };
    let lines = vec![
        format!("config: {}", settings.path),
        format!("engine: {}", s.engine),
        format!("fallback_to_local: {}", s.fallback_to_local),
        format!("dictation_mode: {}", s.dictation_mode),
        format!("batch_no_verbatim: {}", s.batch_no_verbatim),
        format!("batch_numbers_format: {}", s.batch_numbers_format),
        format!("batch_tag_audio_events: {}", s.batch_tag_audio_events),
        format!("model: {}", s.model),
        format!("language: {}", s.language),
        format!("whisper_language: {}", s.whisper_language),
        format!("whisper_model: {}", s.whisper_model.as_str()),
        format!("whisper_threads: {}", s.whisper_threads),
        format!("whisper_beam: {}", s.whisper_beam),
        format!(
            "whisper_adaptive_audio_ctx: {}",
            s.whisper_adaptive_audio_ctx
        ),
        format!("whisper_device: {}", s.whisper_device),
        format!("commit: {}", s.commit),
        format!(
            "vad_silence_threshold_secs: {}",
            s.vad_silence_threshold_secs
        ),
        format!("keyterms: {}", list(&s.keyterms)),
        format!("filter_background_audio: {}", s.filter_background_audio),
        format!("multilang_mode: {}", s.multilang_mode),
        format!("secondary_languages: {}", list(&s.secondary_languages)),
        format!("keepalive_interval_ms: {}", s.keepalive_interval_ms),
        format!("reconnect_context: {}", s.reconnect_context),
        format!("inject: {}", s.inject),
        format!("show_popup: {}", s.show_popup),
        format!("overlay_collapse_secs: {}", s.overlay_collapse_secs),
        format!("tones: {}", s.tones),
        format!("pause_media: {}", s.pause_media),
        format!("live_preedit: {}", s.live_preedit),
        format!("hold_live: {}", s.hold_live),
        format!("commit_timeout_ms: {}", s.commit_timeout_ms),
        format!("clipboard: {}", s.clipboard),
        format!("paste_settle_ms: {}", s.paste_settle_ms),
        format!("max_session_secs: {}", s.max_session_secs),
        format!("history: {}", s.history),
        format!("history_retention_days: {}", s.history_retention_days),
        format!("history_retention_entries: {}", s.history_retention_entries),
        format!("start_at_login: {}", s.start_at_login),
        format!("close_to_tray: {}", s.close_to_tray),
        format!("reduce_motion: {}", s.reduce_motion),
        format!("shortcut: {}", s.shortcut),
        format!("window_box: {window}"),
        format!(
            "key: {}",
            if settings.key_present {
                "present"
            } else {
                "missing"
            }
        ),
    ];
    Ok(lines.join("\n"))
}

fn retry_last_command(rest: &[String]) -> ExitCode {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{RETRY_LAST_USAGE}");
        return ExitCode::SUCCESS;
    }
    if let Some(extra) = rest.first() {
        eprintln!("{PROGRAM}: unexpected argument `{extra}` for retry-last");
        eprintln!("{RETRY_LAST_USAGE}");
        return ExitCode::from(2);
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
    match client.retry_last() {
        Ok(response) if response.ok => {
            if let Some(note) = &response.note {
                // The controller's safe summary names the outcome/destination,
                // never the transcript text or key.
                println!("{note}");
            }
            ExitCode::SUCCESS
        }
        Ok(response) => {
            eprintln!(
                "{PROGRAM}: {}",
                response
                    .error
                    .unwrap_or_else(|| "the running Warp Scribe refused the retry".to_string())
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
    if !status.held_players.is_empty() {
        let held = status
            .held_players
            .iter()
            .map(|player| format!("{} ({})", player.identity, player.mode))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("held players: {held}"));
    }
    Ok(lines.join("\n"))
}

fn addon_command(rest: &[String]) -> ExitCode {
    #[cfg(windows)]
    {
        addon_unsupported_on_windows(rest)
    }
    #[cfg(not(windows))]
    {
        addon_command_unix(rest)
    }
}

#[cfg(windows)]
fn addon_unsupported_on_windows(rest: &[String]) -> ExitCode {
    const MESSAGE: &str = "the fcitx5 addon commands are Linux-only; Windows uses the built-in dictation shortcut input engine";
    if rest
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h" | "help"))
    {
        println!("{ADDON_USAGE}\nWindows: no addon is installed; {MESSAGE}.");
        return ExitCode::SUCCESS;
    }
    if rest.iter().any(|arg| arg == "--json") {
        println!(
            "{}",
            serde_json::json!({"ok": false, "supported": false, "error": MESSAGE})
        );
    } else {
        eprintln!("{PROGRAM}: {MESSAGE}");
    }
    ExitCode::FAILURE
}

#[cfg(not(windows))]
fn addon_command_unix(rest: &[String]) -> ExitCode {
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
#[cfg_attr(windows, allow(dead_code))]
struct AddonFlags {
    json: bool,
    dry_run: bool,
}

#[cfg_attr(windows, allow(dead_code))]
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

#[cfg_attr(windows, allow(dead_code))]
fn addon_status(env: &Env, flags: AddonFlags) -> ExitCode {
    match addon_install::status(env) {
        Ok(report) => print_addon_result(&report, flags.json),
        Err(error) => addon_error(&error),
    }
}

#[cfg_attr(windows, allow(dead_code))]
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

#[cfg_attr(windows, allow(dead_code))]
fn addon_uninstall(env: &Env, flags: AddonFlags) -> ExitCode {
    match addon_install::uninstall(env) {
        Ok(outcome) => print_addon_result(&outcome, flags.json),
        Err(error) => addon_error(&error),
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn addon_error(error: &AddonInstallError) -> ExitCode {
    eprintln!("{PROGRAM}: {error}");
    ExitCode::FAILURE
}

/// Print a human report or its exact serde JSON form. All addon reports are
/// serializable and contain only paths/state, never key or transcript data.
#[cfg_attr(windows, allow(dead_code))]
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

#[cfg_attr(windows, allow(dead_code))]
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

#[cfg_attr(windows, allow(dead_code))]
fn yes_no_path(present: bool) -> &'static str {
    if present { "installed" } else { "missing" }
}

#[cfg_attr(windows, allow(dead_code))]
fn render_route(route: &LoaderRoute) -> String {
    match route {
        LoaderRoute::SystemdUser { unit, pid, .. } => {
            format!("systemd user unit {unit} (fcitx5 pid {pid})")
        }
        LoaderRoute::Unavailable { reason } => format!("unavailable ({reason})"),
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn render_daemon_reload(reloaded: bool, error: Option<&str>) -> String {
    if let Some(error) = error {
        format!("failed ({error})")
    } else if reloaded {
        "ran".to_string()
    } else {
        "not needed".to_string()
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn action_kind(kind: FileActionKind) -> &'static str {
    match kind {
        FileActionKind::Create => "create",
        FileActionKind::Update => "update",
        FileActionKind::Unchanged => "unchanged",
        FileActionKind::Remove => "remove",
        FileActionKind::Missing => "missing",
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn render_action(action: &FileAction) -> String {
    format!(
        "  {:<9} {} — {}",
        action_kind(action.action),
        action.path.display(),
        action.description
    )
}
