# CLI reference

Warp Scribe ships two binaries from the same package:

- **`warp-scribe`** — the tray-first GPUI application. It owns the core, the
  door, the tray, the overlay and the main window.
- **`warp-scribe-cli`** — the console client. It links the headless
  `warp-scribe-core` directly and never imports the GPUI application library.
  It answers `--version` before any core, lock, log or window starts.

This page documents the commands and flags implemented in the current
checkout, then lists the remaining command set planned by T33/T34. The first
pass is still landing those commands; see [Status and coverage](parity.md).

## Conventions

- **Exit codes:** `0` success; `1` the command failed (for example the app is
  not running, the door refused it, validation or a verification failed, or a
  doctor check failed); `2` usage error (unknown command, unknown flag,
  missing/unexpected argument). `--help` and `--version` exit `0`.
- Human-readable errors go to stderr; data and normal output go to stdout.
  Errors report once and never contain the API key; `status` intentionally
  includes the last transcript as its documented field, while other commands
  do not echo transcript text.
- The lifecycle and state commands talk only to the running app's loopback
  door (`127.0.0.1`, token in `~/.warp/scribe/ipc.token`). **They never launch
  the app.** With no running Warp Scribe they print
  `Warp Scribe is not running` to stderr and exit `1`.
- The standalone diagnostics (`doctor`, `verify-key`, `addon`) never need or
  start the app. Planned standalone commands (T33) follow the same rule.

## `warp-scribe` (application)

```text
warp-scribe [--background] [--version | -V]
```

| Flag | Meaning |
|---|---|
| `--background` | Start the core and tray without opening the main window. This is what the autostart entry passes. A repeated background launch pings the running instance and exits. |
| `--version`, `-V` | Print the family support line and exit before any lock, log, window or core starts. |
| (none) | Start normally. A second normal launch forwards `open` to the running instance and exits; it does not create a second core or door. |

Unknown arguments are ignored so a stale desktop shortcut does not block the
window. Closing the main window leaves the app in the tray when
`close_to_tray` is true; quitting from the tray, `warp-scribe-cli quit`, or
closing with `close_to_tray = false` is the explicit quit path that stops
capture, flushes state, clears the endpoint and lock, releases held media and
exits. Under `QuitMode::Explicit` no window closure ends the process by itself.

## `warp-scribe-cli` (console client)

Support line (`--version` / `-V`, accepted with a command too because it is
answered before dispatch):

```text
Warp Scribe 0.1.25 (commit) · channel
```

`--help`, `-h` or `help` as the first argument prints the usage and exits 0.
Unknown commands/flags exit 2.

### Current commands

| Command | Options | Needs running app | Purpose |
|---|---|---|---|
| `start` | none | yes | Start a take in the running app. |
| `stop` | none | yes | Stop the current take. |
| `toggle` | none | yes | Start or stop the running app. |
| `quit` | none | yes | Ask the running app to quit gracefully (stops capture, flushes state, releases media, retires endpoint/lock, exits). |
| `status` | `[--json]` | yes | Show the running app's status snapshot. |
| `addon status` | `[--json]` | no | Read-only fcitx5 addon install/loader/loaded status. |
| `addon install` | `[--dry-run] [--json]` | no | Install the payload and user-owned loader route. Idempotent; never restarts fcitx5 or writes system directories. |
| `addon uninstall` | `[--json]` | no | Remove Warp Scribe's owned addon files and managed drop-in. |
| `doctor` | `[--json] [--online]` | no | Read-only diagnostics with fixes; `--online` verifies the key with a realtime handshake and uploads no audio. |
| `verify-key` | none | no | Verify the stored/environment key with a realtime handshake; prints `valid` or the reason; exits 0 only when valid; uploads no audio. |

`start`, `stop`, `toggle` and `quit` accept no arguments (an extra argument is
a usage error, exit 2). They are the hold/toggle verbs used by the Right Alt
snippet; hold commands never auto-launch the app. `quit` may print a warning
note to stderr if stopping capture reported an error while the quit still
succeeded.

### `status`

Human output has these lines (optional ones appear only when present):

```text
phase: idle
elapsed: 0.0s
phase elapsed: 0.0s
model: scribe_v3_live
live: addon_loaded=true probe_ok=true fallback_reason=none
live state: live
last error: ...
last transcript: ...
spool: ...
```

`status --json` prints one JSON object mirroring the door snapshot:

| Field | Meaning |
|---|---|
| `phase` | `idle`, `connecting`, `recording`, `finalising` or `error`. |
| `elapsed_ms`, `phase_elapsed_ms` | Milliseconds since the take started / since the current phase began. |
| `model` | Model for the current/next take. |
| `last_error` | Last state/error sentence, if any; never a transcript or key. |
| `last_transcript` | Last completed transcript (intentional status field). |
| `spool` | Path of the take's WAV while recording or a failed take kept for retry; absent otherwise. |
| `live` | `{ "addon_loaded": bool, "probe_ok": bool, "fallback_reason": string|null }` — live capability/fallback state. |
| `last_outcome` | Last completed stop outcome: `committed`, `copied` or `nothing`; absent before a completion. |
| `retry_available` | True when a finalised failed WAV exists for `RetryLast`. |
| `held_players` | Array of `{ "identity": ..., "mode": "paused"|"muted" }` for players currently held by the media driver. |

The human `live state` line is `live` when the addon is loaded and the probe
succeeds, `fallback (<reason>)` when a fallback reason is present, or an
unavailable/fallback explanation otherwise. The status snapshot is answered by
the door without waiting for a busy take.

### `addon`

`addon --help`/`help` prints the addon usage; unknown subcommands/flags exit 2.
Errors exit 1. The commands operate only on user-owned files:

1. **Payload lookup order:** `WARP_SCRIBE_ADDON_DIR` (explicit override; if set
   to a directory that lacks the library or `.conf`, it fails instead of
   falling through), then `$XDG_DATA_HOME/warp-scribe/fcitx5` (normally
   `~/.local/share/warp-scribe/fcitx5`), then
   `<exe-dir>/../share/warp-scribe/fcitx5` for an extracted release. Both
   `libwarp_scribe_commit.so` and `warp_scribe_commit.conf` are required.
2. **Install targets:** copies the payload's `.conf` to
   `$XDG_DATA_HOME/fcitx5/addon/warp_scribe_commit.conf`, leaves the library
   and payload in `$XDG_DATA_HOME/warp-scribe/fcitx5/`, and — when the running
   fcitx5 process is owned by a discovered systemd user unit — writes the
   user drop-in
   `$XDG_CONFIG_HOME/systemd/user/<unit>.service.d/10-warp-scribe-addon.conf`
   with `FCITX_ADDON_DIRS=<payload>:/usr/lib/fcitx5` (preserving any existing
   entries). It runs `systemctl --user daemon-reload` only when the drop-in
   changed. It never writes `~/.config/hypr`, system directories or `/usr`, and
   never restarts fcitx5.
3. **No guessed unit:** when fcitx5 is not in a systemd user `.service` unit,
   or the unit/PID cannot be confirmed, `addon install` reports the unavailable
   route and prints the exact manual `FCITX_ADDON_DIRS` step (and the explicit
   administrator fallback) instead of guessing. The app's setup command is the
   installer; the suite build stages the payload only.
4. **After installing:** restart fcitx5 yourself (`systemctl --user restart
   <unit>`, or log out/in) when status says a restart is needed; the app never
   restarts it. `addon status` reports whether the library/conf are installed,
   whether the drop-in is configured, the discovered route, fcitx5 PID, whether
   the library is loaded in the running fcitx5, whether a restart is needed,
   notes and manual steps. `addon uninstall` removes only owned files and the
   managed drop-in. The old `/scribe` addon is untouched.

Reports are serializable JSON with `--json`: `AddonStatusReport`,
`InstallPlan` (for `--dry-run`; no files written), `InstallOutcome` and
`UninstallOutcome` from `warp-scribe-core::addon_install`. Human output lists
every action with `create`, `update`, `unchanged`, `remove` or `missing`, the
route, daemon-reload state and manual fallback/restart steps. No report
contains the API key or a transcript.

### `doctor`

`doctor [--json] [--online]` is read-only: it never edits files, changes
services, starts the app or opens the microphone. It prints one line per check
with `ok`, `warn` or `fail`, and a hint for warnings/failures; any `fail` exits
1, warnings do not. `--json` prints a pretty JSON array of
`{ "id", "level", "message", "hint" }`; every check has a non-empty hint.
`--online` runs the realtime key handshake (network, no audio); the key is
redacted from every message/hint even if the server echoes it.

The stable check ids emitted by the current code are:

| Id | What it checks |
|---|---|
| `paths` | `HOME`/data folders resolve (fail if not). |
| `config` | `settings.json` parses; warnings for clamped values or loose `0600` mode; fail on malformed data/newer schema. |
| `key_present` | A key exists in `ELEVENLABS_API_KEY` or the key file; reports source without value. |
| `key_permissions` | Key file is private (warn if group/other readable) or key comes from the environment. |
| `key_online` | Skipped offline; with `--online` verifies the key via realtime handshake (no audio); fail names the reason. |
| `bin_pw_record` | `pw-record` on PATH (fail if missing; capture needs PipeWire). |
| `bin_pw_play` | `pw-play` on PATH (warn when `tones` is on; ok when tones are off). |
| `bin_wl_copy` | `wl-copy` on PATH (fail unless `inject = live`, where missing is a warning because live never pastes). |
| `bin_wl_paste` | `wl-paste` on PATH (warn; only clipboard restore needs it, and restore is inert in the v0.1 route). |
| `keybinding` | Generated Right Alt snippet exists and looks complete (warn if missing/incomplete); hint prints the one owner load line. |
| `wayland_protocols` | Advertised `wl_seat`, wlr foreign-toplevel and virtual-keyboard protocols; missing protocols are a warn because the T06 fallback is clipboard-only. |
| `fcitx5_service` | fcitx5 running; missing is warn for `auto`/`deferred` and fail for `live`. |
| `addon_loader` | Discovered systemd user drop-in current; warn if missing/stale or route unavailable with manual fallback. |
| `addon_loaded` | Warp Scribe addon installed and loaded; warn/fail depending on `inject = live` and exact installed/restart-needed state. |
| `addon_probe` | Token probe: loaded addon answers and a focused input context has a fresh token (empty token is a warn; addon/fcitx errors are reported with the `live` severity). |
| `inject_fallback` | Names the T06 clipboard-only fallback and warns when `inject = live` lacks fcitx5/addon. |
| `app` | Running app door answers status; missing app is a fail (doctor never launches it). |
| `media_ticket` | `media-pause.json` readability/version/held players; warns for stale/corrupt ticket or players held while app is not running. |
| `recovery` | Newest failed take available for retry (ok; names size/path), or spool read error (warn). |
| `autostart` | `start_at_login` matches the user autostart entry; warns on drift, never writes it. |
| `spool` | Recordings count/bytes; warns above 50 MB or on read errors. |
| `history` | History entry count/mode; warns on loose mode or corrupt file. |
| `import_report` | Old-app import report status; shows imported/nothing/needs-confirmation/failed and that old history/audio were not imported. |

`doctor --help` prints usage and exits 0; an unknown argument prints the error
and usage and exits 2. If `HOME` is unset the report has only the `paths` fail
and still prints valid JSON with `--json`.

### `verify-key`

`verify-key` has no flags besides `--help`. It reads `settings.json`, the key
(environment first, then key file) and performs the Scribe realtime
`session_started` handshake with **no audio upload**. It prints `valid` to
stdout and exits 0 when valid; a refusal reason is printed and exits 1; no key
or a network/error case prints a sentence to stderr and exits 1. It writes
nothing. Warnings about settings/key-file permissions go to stderr.

## Planned commands (T33/T34/T26 — not yet in this checkout)

The v0.1 plan adds the remaining old-app command set. At this first-pass
documentation point they are **not** in `warp-scribe-cli`'s `USAGE` or
dispatch; final documentation verification will happen after T33/T34/T26
land. Their intended contracts from the task cards are:

| Planned command | Shape | Purpose / contract |
|---|---|---|
| `config path` / `config check` | standalone | Print resolved paths; parse config and report key presence/source without printing the key. |
| `history [--json] [--limit N]` | standalone | List history newest-first (the planned task card names JSON/limit; `--limit 0` likely all, final flags to verify). |
| `history search <text> [--json]` | standalone | Turkish-lenient search over history text, newest first. |
| `history clear --yes` | live app (T34) | Clear history through the running app after confirmation; without `--yes` report count and exit 0. |
| `usage [--json]` | standalone | Sum stored durations for this month (UTC) and all time; no network call. |
| `copy-last` | standalone | Copy the selected/newest history entry's text once. |
| `paste-last [--id <entry>]` | live app (T34) | Paste one history entry through the app's router at most once; missing app exits 1 with a sentence and no auto-launch. |
| `media status [--json]` | standalone | Report held MPRIS players from the ticket. |
| `media resume` | standalone | Release held media; missing ticket is an empty success. |
| `retry-last` | live app (T26/T33) | Batch-transcribe the newest failed WAV, deliver at most once (clipboard-copy under the T06 route), record history/usage once with source `retry-last`, delete the WAV on success; no failed take is a quiet exit-0 no-op. |
| `settings [--json]`, `settings get`, `settings set <key> <value>` | live app (T34) | Report the schema values/path/key presence (never the key); validate, write atomically and apply live; comma-separated lists; mid-take only `keyterms` is accepted, others refused. |
| `transcribe --file <wav>` | standalone (T33) | Batch or realtime file transcription for debugging/measurement, with events/JSON output; parser rules and mode flag to verify at final pass. |

Planned commands must not auto-launch the app and must keep the same exit
conventions (0/1/2) and redaction rules. `doctor`, `verify-key`, and the addon
commands from T29/T15 are already implemented above.

## App-required vs standalone behaviour

- **Live/app-required:** `start`, `stop`, `toggle`, `status`, `quit`,
  `retry-last`, `settings`, `settings set`, `history clear`, `paste-last` and
  the UI's re-paste action. They require the running app's door; none launches
  the app.
- **Standalone/read-only:** `doctor`, `verify-key`, `addon status`, `addon
  install`, `addon uninstall`, and the planned `config`, `history` read/search,
  `usage`, `copy-last`, `media`, `transcribe`. They read/write only their own
  local files or perform an explicitly requested network handshake.
- **Deliberate difference from `omarchy-scribe`:** there is no `daemon` verb
  (Warp Scribe's GUI owns the core) and no Omarchy backend-selection/helper
  commands. Hold verbs stay distinct and never auto-launch the app.
