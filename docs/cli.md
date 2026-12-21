# CLI reference

Warp Scribe ships two binaries from the same package:

- **`warp-scribe`** — the tray-first GPUI application. It owns the core, the
  door, the tray, the overlay and the main window.
- **`warp-scribe-cli`** — the console client. It links the headless
  `warp-scribe-core` directly and never imports the GPUI application library.
  It answers `--version` before any core, lock, log or window starts.

> **Documentation status:** current documentation for the v0.1.42 Linux
> release. The CLI, doctor, History view/re-paste, Settings and onboarding
> surfaces are all part of the release; T39 and T40 are recorded. See
> [Status and coverage](parity.md). The local Whisper Medium engine
> (`engine = "whisper"`, retry fallback, selected local model ids and the
> doctor local checks) and the selectable Live/Batch dictation mode
> (`dictation_mode`, the Scribe batch options and their model strings) are
> implemented in the current checkout; they are not part of the published
> v0.1.42 assets.

## Conventions

- **Exit codes:** `0` success; `1` the command failed (for example the app is
  not running, the door refused it, validation or a verification failed, a
  history/clipboard/ticket operation failed, or a doctor check failed); `2`
  usage error (unknown command, unknown flag, missing/unexpected argument,
  bad `--limit`/`--mode`/`--pace`/missing `--file`). `--help` and `--version`
  exit `0`.
- Every command accepts `--help`/`-h` as its first/any argument where noted and
  prints its usage; usage errors print the error and the relevant usage to
  stderr.
- Human-readable errors go to stderr; data and normal output go to stdout.
  Errors report once and never contain the API key; `status` intentionally
  includes the last transcript as its documented field, while other commands
  do not echo transcript text.
- The lifecycle and state commands talk only to the running app's loopback
  door (`127.0.0.1`, token in `~/.warp/scribe/ipc.token`). **They never launch
  the app.** With no running Warp Scribe they print
  `Warp Scribe is not running` to stderr and exit `1`. Standalone commands
  never require, launch or create the app/door.
- A `--version`/`-V` anywhere in the argument list is answered before dispatch
  with the family support line.
- Running `warp-scribe-cli` with no arguments prints the usage to stderr and
  exits `2`. This is deliberate: the old app printed its version and exited
  `0`, but a bare console command is now a usage error like any other missing
  verb (the version answer is `--version` / `-V`).
- `history clear` accepts only `--yes`; `--json` remains an ignored global
  flag. `--limit` and any other extra/unknown argument are usage errors
  (exit `2`) and never clear or count history.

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

Support line (`--version` / `-V`):

```text
Warp Scribe 0.1.42 (commit) · channel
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
| `doctor` | `[--json] [--online]` | no | Read-only diagnostics with fixes; `--online` verifies the key with a realtime handshake and uploads no audio; with the local engine also reports `local_model` and `local_runtime`. |
| `verify-key` | none | no | Verify the stored/environment cloud key with a realtime handshake; prints `valid` or the reason; exits 0 only when valid; uploads no audio. Remains a cloud check even when the local engine is selected. |
| `config path` | none | no | Print the resolved new file paths (never the key value). |
| `config check` | none | no | Parse settings, report warnings/key presence and source; never prints the key. |
| `history` | `[--json] [--limit N]` | no | List history newest-first; default limit 20, `--limit 0` = all. |
| `history search <text>` | `[--json] [--limit N]` | no | Turkish-lenient search over history text, newest-first. |
| `history clear [--yes]` | none | yes | Count history entries through the running app; `--yes` clears them through the app. |
| `usage` | `[--json]` | no | Local dictation totals this month (UTC) and all time; no network/key. |
| `copy-last` | `[--id <entry>]` | no | Copy the newest or selected history entry's text to the Wayland clipboard with `wl-copy`. |
| `paste-last` | `[--id <entry>]` | yes | Re-paste the newest or selected history entry through the running app: one token-verified insert, or one clipboard-copy fallback. |
| `media` / `media status` | `[--json]` | no | Read-only view of players recorded in the passive MPRIS ticket. |
| `media resume` | `[--json]` (ignored) | no | Give held players back and retire the ticket; works with the app stopped. |
| `transcribe --file <wav>` | `[--mode batch\|realtime] [--json] [--events] [--pace realtime\|none]` | no | Transcribe a 16 kHz mono 16-bit WAV with the selected engine (default realtime): Scribe cloud or local Whisper (selected model). |
| `settings` / `settings get` | `[--json]` | yes | Read the full settings snapshot through the running app (path + values + key presence; never the key). |
| `settings set <key> <value> ...` | `[--json]` | yes | Validate, write atomically and apply settings live through the running app (40 keys, including `engine`, `fallback_to_local`, `dictation_mode`, the batch keys, `language`/`whisper_language`, the local performance/model keys, `overlay_collapse_secs` and `shortcut`). |
| `retry-last` | none | yes | Ask the running app to transcribe and deliver the newest failed recording once, using the app's engine and retry-fallback logic. |

`start`, `stop`, `toggle` and `quit` accept no arguments (an extra argument is
a usage error, exit 2). They are the hold/toggle verbs used by the selected
dictation shortcut (default Right Alt)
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
| `model` | Model for the current/next take. The selected local model id (`whisper-medium`, `whisper-medium-q5_0`, `whisper-large-v3-turbo` or `whisper-small`) when the local engine is selected (live or batch); otherwise the configured live Scribe `model`, or `scribe_v3` in cloud batch mode. |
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
redacted from every message/hint even if the server echoes it. With
`engine = "whisper"`, two additional checks (`local_model`, `local_runtime`)
are emitted and a missing key is reported as an OK info note for
`key_present`; `--online` and `verify-key` remain cloud key checks, and doctor
never downloads the local model. With the default `elevenlabs` engine the
existing check ids and their behaviour are unchanged.

The stable check ids emitted by the current code are:

| Id | What it checks |
|---|---|
| `paths` | `HOME`/data folders resolve (fail if not). |
| `config` | `settings.json` parses; warnings for clamped values or loose `0600` mode; fail on malformed data/newer schema. |
| `language` | The selected engine's language (`language` for ElevenLabs, `whisper_language` for Whisper) is `auto` or a valid 2–3 letter code (warn if invalid); info line normally names the code. |
| `key_present` | A key exists in `ELEVENLABS_API_KEY` or the key file; reports source without value. With the local engine and no key this is `ok` with an info note (the local engine needs no key). |
| `key_permissions` | Key file is private (warn if group/other readable) or key comes from the environment. |
| `key_online` | Skipped offline; with `--online` verifies the key via realtime handshake (no audio); fail names the reason. With no key it is reported as skipped. |
| `bin_pw_record` | `pw-record` on PATH (fail if missing; capture needs PipeWire). |
| `bin_pw_play` | `pw-play` on PATH (warn when `tones` is on; ok when tones are off). |
| `bin_wl_copy` | `wl-copy` on PATH (fail unless `inject = live`, where missing is a warning because live never pastes). |
| `bin_wl_paste` | `wl-paste` on PATH (warn; only clipboard restore needs it, and restore is inert in the v0.1 route). |
| `keybinding` | Generated dictation shortcut snippet (default Right Alt) exists and looks complete (warn if missing/incomplete); hint prints the one owner load line. |
| `wayland_protocols` | Advertised `wl_seat`, wlr foreign-toplevel and virtual-keyboard protocols; missing protocols are a warn because the T06 fallback is clipboard-only. |
| `fcitx5_service` | fcitx5 running; missing is warn for `auto`/`deferred` and fail for `live`. |
| `addon_loader` | Discovered systemd user drop-in current; warn if missing/stale or route unavailable with manual fallback. |
| `addon_loaded` | Warp Scribe addon installed and loaded; warn/fail depending on `inject = live` and exact installed/restart-needed state. |
| `addon_probe` | Token probe: loaded addon answers and a focused input context has a fresh token (empty token is a warn; addon/fcitx errors are reported with the `live` severity). |
| `inject_fallback` | Names the T06 clipboard-only fallback, reports `inject = clipboard`/`"overlay"` explicitly, and warns when `inject = live` lacks fcitx5/addon. |
| `app` | Running app door answers status; missing app is a fail (doctor never launches it). |
| `media_ticket` | `media-pause.json` readability/version/held players; warns for stale/corrupt ticket or players held while app is not running. |
| `recovery` | Newest failed take available for retry (ok; names size/path), or spool read error (warn). |
| `autostart` | `start_at_login` matches the user autostart entry; warns on drift, never writes it. |
| `spool` | Recordings count/bytes; warns above 50 MB or on read errors. |
| `history` | History entry count/mode; warns on loose mode or corrupt file. |
| `local_model` | `engine = "whisper"` only: the selected pinned model file under `~/.warp/scribe/models/`; `ok` when present, correctly sized and SHA-256 verified, `warn` while a `.part` download is in progress, `fail` when missing or invalid. Hints name the pinned size/SHA-256 and the Settings download; doctor never downloads it. |
| `local_runtime` | `engine = "whisper"` only: the selected model, configured threads (auto or 1–16), final beam, adaptive encoder window and device (`cpu`, or `vulkan` when built with the optional feature) plus the CPU (best effort); always `ok`. |

`doctor --help` prints usage and exits 0; an unknown argument prints the error
and usage and exits 2. If `HOME` is unset the report has only the `paths` fail
and still prints valid JSON with `--json`.

There is no CLI model-download command. The model is downloaded only by the
explicit Settings → Dictation / onboarding action, or placed manually at
`~/.warp/scribe/models/ggml-medium-q8_0.bin` (823,369,779 bytes, SHA-256
`42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502`);
`doctor` reports its state read-only.

### `verify-key`

`verify-key` has no flags besides `--help`. It reads `settings.json`, the key
(environment first, then key file) and performs the Scribe realtime
`session_started` handshake with **no audio upload**. It prints `valid` to
stdout and exits 0 when valid; a refusal reason is printed and exits 1; no key
or a network/error case prints a sentence to stderr and exits 1. It writes
nothing. Warnings about settings/key-file permissions go to stderr. It remains
a cloud check when `engine = "whisper"`; the local engine needs no key, so a
local-only user has no key to verify.

### `config path` / `config check`

Standalone and read-only (never needs the app, never creates state):

- `config path` prints five lines: `config=…`, `key=…`, `history=…`,
  `recordings=…`, `logs=…` for the resolved paths. Other apps' paths are never
  resolved or listed.
- `config check` loads `settings.json` (missing file = defaults), prints
  sanitization/permission/language warnings to stderr with a `warning:` prefix,
  then stdout `config: ok (<path>)` and `key: present (<source>)` or
  `key: missing`. It exits 0 with a missing key; it exits 1 only on a settings
  parse error (stdout empty, file untouched). The key value is never printed.
- Missing subcommand/unknown subcommand/extra arguments/`--help` follow the
  usual exit 2/exit 0 conventions with `config path|check` usage.

### `history [--json] [--limit N]` / `history search <text>` / `history clear [--yes]`

`history` and `history search` are standalone; they read the versioned history
file without the app. `history clear` is **app-required** (below). Default limit is
`20` newest entries; `--limit 0` shows all; a non-numeric/missing limit is a
usage error (exit 2). `history search` joins the remaining words into one query
with spaces and uses the Turkish-lenient fold (`İ`, `I`, `ı`, `i` compare as
`i`); an empty query is exit 2, an unknown argument is exit 2.

- Human output: `no dictations yet` or one line per entry (date, model,
  duration, whitespace-collapsed text, newest first).
- `--json`: pretty JSON array of full history entries (fields: `id`,
  `started_at`, `ended_at`, `model`, `language`, `text`, `duration_ms`, optional
  `outcome`, `error`, `source`).
- A corrupt/unknown-version history is copied to `history.json.bak` (by
  `History::open`) with a warning; warnings go to stderr and never echo
  transcript text.
- `history clear` talks only to the running app's door and never launches it;
  with no running app it prints `Warp Scribe is not running` and exits 1.
  - `history clear` (no `--yes`) asks the running core for the current entry
    count, prints exactly
    `This removes <N> history entries.` and
    ``Run `warp-scribe-cli history clear --yes` to confirm.``, and exits 0
    without changing the history document. Zero entries prints
    `This removes 0 history entries.` and exits 0.
  - `history clear --yes` asks the running core to clear the shared history
    document (it writes an empty versioned history atomically through the
    app; the CLI never removes the history file itself), prints
    `history cleared` to stdout on success, and exits 0.
  - Only `--yes` is meaningful after `clear` (the global `--json` flag is
    accepted and ignored for clear); any other/extra argument (including a
    misspelled flag) is a usage error (exit 2) and never clears. A door/clear
    failure exits 1 with a sentence. `history --help` documents
    `history clear [--yes]`.

### `usage [--json]`

Standalone; sums stored history durations for this month (UTC) and all time;
no network call and no key. Human output is two lines (`this month (UTC): …` /
`all time: …`, or "no dictations yet"). `--json` prints pretty JSON:

```json
{"month":{"dictations":0,"duration_ms":0},"all":{"dictations":0,"duration_ms":0}}
```

Unknown arguments exit 2; `--help` prints usage and exits 0.

### `copy-last [--id <entry>]`

Standalone; copies the newest history entry (or the entry selected by
`--id <id>` / `--id=<id>` from `warp-scribe-cli history --json`) to the Wayland
clipboard through `wl-copy`, using text on stdin so leading dashes/long text
are safe. It never needs or creates the app/door. Success prints nothing and
exits 0. Missing history/entry/empty entry text, an unknown id, a missing
`wl-copy` or a clipboard failure print a clear error and exit 1; missing/empty
`--id` or unknown flags exit 2.

### `paste-last [--id <entry>]`

**App-required.** Re-pastes the newest history entry, or the entry selected by
`--id <id>` / `--id=<id>` from `warp-scribe-cli history --json`, through the
running app's door; it never launches the app. Missing app prints
`Warp Scribe is not running` and exits 1; missing/empty `--id`, `--id=`, or
unknown arguments are usage errors (exit 2). The core looks up the entry;
missing history, an unknown id, an empty-text entry, a busy take (connecting/
recording/finalising) or a failed paste reports a clear error and exits 1, no
entry is pasted, and the transcript is never printed. A busy take error is
`stop the current dictation before pasting a history entry`.

While idle, the core performs a **target/token-verified** re-paste:

1. It requires an active external target that is not Warp Scribe (own
   `warp-scribe*` windows are never targets) and a live fcitx5 focus token.
2. It re-checks that the active target is still the same external target, then
   calls `CommitStringFor(token, text)` exactly once through the focus-token
   addon (`Pasted <N> characters.`, `paste_outcome: committed`).
3. If no external target/token can be confirmed, the target changed, the
   addon/fcitx call fails, or Warp Scribe itself is focused, it falls back to
   exactly **one** clipboard copy with a safe reason message
   (`Copied to clipboard instead: <reason>.`, `paste_outcome: copied`); it
   never does both and never sends a synthetic key chord (T06 remains
   clipboard-only).
4. If the clipboard fallback also fails, the command prints the safe error to
   stderr and exits 1.

On success the CLI prints the door note to stdout (`Pasted N characters.` or
`Copied to clipboard instead: <reason>.`, never transcript text) and exits 0.
The door response also carries `paste_outcome` (`committed`/`copied`) and
`note`. `--help` prints the usage; there is no `--json` flag. The History
view's Paste action calls the same target-verified core/session path after
hiding the main window and waiting for the previous app to regain focus; a
committed insert leaves the window hidden with the external target focused, a
clipboard-copy fallback or error reopens History with the safe notice/error,
Paste is disabled while a take is active, and it never pastes twice.

### `media [status] [--json]` / `media resume`

Standalone; reads the passive MPRIS ticket at `~/.warp/scribe/media-pause.json`
without modifying it. `status` is the default action.

- `media status [--json]`: a missing, unreadable, corrupt or future-version
  ticket is an empty success (`[]` in JSON, `Media: nothing paused by Scribe.`
  in human mode). Human lines are `<mode>: <identity> — <title>` (or without
  the title); `--json` is a JSON array of the ticket's held-player records with
  `bus`, `identity`, `title` and `hold` (`{"mode":"paused"}` or
  `{"mode":"muted","volume":…}`). That JSON can contain private player/title
  data; the running-app `status` exposes only identity and mode.
- `media resume`: releases the held players and retires the ticket; works with
  the app stopped. It prints `Media resumed.` when a ticket was retired or
  `Nothing was paused by Scribe.` when there was no ticket, and exits 0
  (missing ticket is an empty success). `--json` is accepted but ignored for
  resume. Unknown action/extra argument exits 2.
- The app also recovers crash-left tickets at its own start/quit.

### `transcribe --file <wav> [--mode batch|realtime] [--json] [--events] [--pace realtime|none]`

Standalone file transcription through the engine-aware provider seam; never
opens the microphone, starts the app or touches its door. It reads
`settings.json` and the key like the app (the local engine needs no key),
printing warnings to stderr.

- `--file <wav>` (required; accepts `--file <path>` or `--file=<path>`): a
  16 kHz mono 16-bit WAV; invalid/missing WAV is a failure (exit 1, with JSON
  still parseable when `--json` is set).
- `--mode batch|realtime` (default `realtime`): for Scribe, batch posts the
  original WAV to Scribe batch and realtime streams 100 ms PCM16 chunks; for
  the local engine, batch transcribes the whole WAV once with the final beam
  and realtime runs the live silence/preview gate over the WAV (previews are
  `partial:` events, finals are `committed:`). Batch requests use the current
  batch options from settings (`language`, `keyterms`, `batch_no_verbatim`,
  `batch_numbers_format` and `batch_tag_audio_events`) and the Scribe
  `scribe_v3` → `scribe_v2` model fallback; the local engine ignores the
  three Scribe batch options.
- `--pace realtime|none` (default `realtime`): realtime pacing or send as fast
  as possible (realtime mode).
- `--events`: prints `partial:`/`committed:`/`error:` event lines as they
  arrive; goes to stderr when `--json` is set so JSON remains parseable.
- `--json`: prints one compact JSON object `{text, segments, model, duration_s,
  error?}` (the `Transcription` serde shape) even for setup failures where
  possible. Without `--json`, success prints the text; failures print the error
  to stderr and exit 1. Usage errors exit 2. With `engine = "elevenlabs"` this
  is a paid network request; with `engine = "whisper"` it uses the local model
  and makes no network call (the model must already be present and verified).

### `settings [--json]` / `settings get [--json]` / `settings set <key> <value> ... [--json]`

App-required (the running app must own the door; never launches it). `settings`
and `settings get` show the full snapshot; `settings set` sends validated
key/value changes through the door. Missing app prints `Warp Scribe is not
running` (exit 1); invalid subcommand/odd or empty key/value pairs/extra
arguments exit 2. `settings --help` lists the 40 keys, including the four
dictation-mode/batch keys, the five local Whisper tuning/model keys and
`shortcut`.

- Snapshot JSON (`--json`) is one compact object with the flattened schema
  fields (the 40 editable keys plus `window_box`) plus `path` and
  `key_present`; the key value is never present. Human output lists
  `config: <path>`, `engine`, `fallback_to_local`, `dictation_mode`, the three
  batch keys and `shortcut` in addition to every other field (lists as
  comma-separated or `none`, `window_box` as `x=… y=… w=… h=…` or `none`), and
  `key: present|missing`. `--json` may appear anywhere in the arguments.
- `settings set <key> <value> [<key> <value> ...]`: keys are the 40 editable
  fields listed in [Configuration](configuration.md#keys) (`engine`,
  `fallback_to_local`, `dictation_mode`, `batch_no_verbatim`,
  `batch_numbers_format`, `batch_tag_audio_events`, `model`, `language`,
  `whisper_language`, `whisper_model`, `whisper_threads`, `whisper_beam`,
  `whisper_adaptive_audio_ctx`, `whisper_device`, `commit`,
  `vad_silence_threshold_secs`, `keyterms`,
  `filter_background_audio`, `multilang_mode`, `secondary_languages`,
  `keepalive_interval_ms`, `reconnect_context`, `inject`, `live_preedit`,
  `hold_live`, `commit_timeout_ms`, `clipboard`, `paste_settle_ms`,
  `overlay_collapse_secs`,
  `show_popup`, `tones`, `pause_media`, `max_session_secs`, `history`,
  `history_retention_days`, `history_retention_entries`, `start_at_login`,
  `close_to_tray`, `reduce_motion`, `shortcut`). `keyterms`/`secondary_languages`
  are comma-separated lists; `engine` is `elevenlabs` or `whisper`;
  `dictation_mode` is `live` or `batch`; `batch_numbers_format` is `digits` or
  `words`; `fallback_to_local`, `batch_no_verbatim` and
  `batch_tag_audio_events` are `true` or `false`; `shortcut` is lowercase
  modifiers plus one key (`ctrl+shift+space`, `f9`), with Linux default
  `right-alt` and Windows default `ctrl+shift+space` (Windows refuses
  `right-alt` and `super` combinations). Validation, atomic write and
  live apply happen in the core; a rejected value leaves the running config
  and file untouched (exit 1
  with the core's sentence on stderr). `osd`, `keep_audio` and `key_file` are
  not settings. During a take only `keyterms` is accepted; live mode forwards
  it to the running session, while batch mode saves it for the next take (a
  batch take that has already started finalising keeps its snapshot and the
  note says so). Other changes, including `engine`, `fallback_to_local` and
  `dictation_mode`, are refused with
  `stop the current dictation before changing
  settings`. An idle engine/mode change applies to the next take. A successful
  `set` prints the updated snapshot on stdout and the door note
  (`saved and applied`, `saved and applied to the running take`, or
  `saved; the batch take already started finalising`) to stderr prefixed with
  `warp-scribe-cli: `.

### `retry-last`

App-required; no flags besides `--help`; extra arguments exit 2. It asks the
running app (door `RetryLast`) to transcribe the newest failed WAV once through
the app's current engine and retry-fallback logic: Scribe batch for
`engine = "elevenlabs"` normally, or the verified local model when the local
engine is selected or `fallback_to_local` applies to this failed-take retry,
write the empty `0600` `<take>.txt` metadata marker, deliver at most once,
record the recovered text in history when history is enabled (once, with
source `retry-last`; usage reflects the stored entries; model
the selected local model id for a local retry), and delete the WAV on success. Cloud
retries use the current batch options from settings (`language`, `keyterms`,
`batch_no_verbatim`, `batch_numbers_format`, `batch_tag_audio_events`) and the
`scribe_v3` → `scribe_v2` model fallback; the three Scribe batch options do
not apply to a local retry, which uses `whisper_language`. It never
prints transcript text. If the local model is missing or invalid while
`engine = "elevenlabs"`, retry keeps its cloud behaviour; if a local retry
fails, the WAV stays spooled and no automatic cloud retry is attempted. On
success it
prints the controller's safe summary to stdout and exits 0, for example
`No failed recording to retry.`, the no-speech message, or
`Retried <file>: insertion was unavailable, so the text is on the clipboard and
in history (finished marker <path>).` (under the v0.1 T06 clipboard-only route
delivery is a clipboard copy; a future approved paste route could report
`pasted`). A failed retry/refusal prints the next-step error to stderr and
exits 1; with no running app it prints `Warp Scribe is not running` and exits 1.

## Implementation status

v0.1.42 is the v0.1 Linux release: the T33/T34 CLI, T25 History view/re-paste,
T30–T31 Settings panes and T32 onboarding (with the T39 parity audit and T40
release/suite pin) are complete. The local Whisper Medium engine's CLI surface
(`engine`/`fallback_to_local`, selected local model ids (`whisper-medium` default), local doctor
checks, keyless local `transcribe`, and engine/fallback-aware `retry-last`) and
the Live/Batch dictation mode's CLI surface (`dictation_mode`, the Scribe
batch options, `scribe_v3` status model for cloud batch and the `settings`
text output including `shortcut`) are implemented in the current checkout, not
in the published v0.1.42 assets. See [Status and coverage](parity.md).

## App-required vs standalone behaviour

- **Live/app-required:** `start`, `stop`, `toggle`, `status`, `quit`,
  `retry-last`, `settings`/`settings get`/`settings set`, `history clear`,
  `paste-last` and the UI re-paste action. They require the running app's
  door; none launches the app.
- **Standalone/read-only or local-file:** `doctor`, `verify-key`, `addon
  status`, `addon install`, `addon uninstall`, `config`, `history` read/search,
  `usage`, `copy-last`, `media`, `transcribe`. They read/write only their own
  local files, perform an explicitly requested network call, or copy to the
  Wayland clipboard; they never need or launch the app.
- **Deliberate difference from `omarchy-scribe`:** there is no `daemon` verb
  (Warp Scribe's GUI owns the core) and no Omarchy backend-selection/helper
  commands. Hold verbs stay distinct and never auto-launch the app.
