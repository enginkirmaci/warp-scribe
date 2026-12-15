# Privacy

Warp Scribe is a thin Linux dictation client for ElevenLabs Scribe. It does
not transcribe locally; live dictation and failure retries cannot work without
sending audio to ElevenLabs. This page describes exactly what leaves the
machine and what is stored locally, based on the current code and the v0.1
plan. It is not copied from the old Omarchy app's documentation.

> **Documentation status:** current documentation for v0.1 Linux (app baseline
> 0.1.36, commit `006cb29`). See [Status and coverage](parity.md) for what is implemented and
> the remaining T39/T40 release gates.

## What leaves the machine

- **Live dictation:** 16 kHz mono 16-bit PCM audio in 100 ms chunks over TLS to
  ElevenLabs Scribe Realtime:
  `wss://api.elevenlabs.io/v1/speech-to-text/realtime`. The same connection
  returns partial and committed text. The request carries the active settings
  that shape recognition: model, language/secondary-language hints, non-empty
  keyterms, commit strategy, VAD threshold and the Scribe v3-only options
  (background filtering, multilingual mode, keepalive). On a reconnect the
  last 50 characters already shown ride along as `previous_text`; audio
  captured during the connection gap is replayed (up to two seconds).
- **Failed-take retry (`retry-last`):** the failed take's WAV, over HTTPS to
  `https://api.elevenlabs.io/v1/speech-to-text`, using Scribe batch
  (`scribe_v3`, then `scribe_v2` on a model refusal). Retry is a paid request
  and is only run when the user chooses it (the tray Retry action, the
  notification Retry action, or `warp-scribe-cli retry-last`).
- **File transcription (`transcribe --file <wav>`):** the selected WAV is
  sent to the same Scribe batch endpoint (`--mode batch`) or streamed as 16 kHz
  PCM through the realtime endpoint (`--mode realtime`, the default). This is a
  paid request started explicitly by the user; it never opens the microphone
  or the app.
- **Key verification (`verify-key`, `doctor --online`, and the Settings/
  onboarding Verify current key / Verify & save flows):** one realtime
  `session_started` handshake with the key; **no audio is uploaded**. This
  replaces the old app's silence-upload check. It still uses the network and
  authenticates to ElevenLabs. A new key typed in Settings/onboarding stays in
  memory for the handshake and is only written to the private key file after a
  valid result.
- **No telemetry, analytics, crash reporting or update check.** Warp Scribe
  has no other network path and no endpoint configured from the environment.
  It does not call Omarchy, Hyprland IPC or any desktop helper service.

ElevenLabs' handling of the audio is governed by the user's account agreement
with ElevenLabs; Warp Scribe cannot delete data on the remote side. A key kept
in the environment or on disk can make billed requests; use a restricted key
where the account supports one and revoke it at ElevenLabs if it leaks.

## What is stored locally

All of Warp Scribe's own state lives under `~/.warp/scribe` (resolved from
`HOME`; it does not follow `XDG_DATA_HOME`). The directory is private (`0700`).
Logs share `~/.warp/logs`, the suite's shared log folder.

| Path | Mode | Contents and retention |
|---|---|---|
| `settings.json` | `0600` | Flat JSON settings, schema version 1; no API key. See [Configuration](configuration.md). |
| `history.json` | `0600` | Text + metadata only: id, start/end timestamps, model, language, text, duration and optional outcome/error/source markers. Never an audio path. Retention defaults to 30 days / 1,000 entries. A corrupt or unknown-version file is copied to `history.json.bak` and a fresh history starts; the backup is kept until the user removes it. `history = false` stops new writes without deleting the file. |
| `api-key` | `0600` | The ElevenLabs API key in plaintext, in a `0700` directory. `$ELEVENLABS_API_KEY` takes precedence. See [The API key](#the-api-key). |
| `recordings/` | dir `0700` | Private 16 kHz mono WAV spool. Every take is written here while recording (`0600`, recognisable unfinished header). A successful or empty take deletes its WAV. A failed take keeps its WAV for `retry-last`; the spool prunes WAVs older than 7 days or beyond 200 MB, always keeps the newest failed take, and never touches a take while it is being recorded. A successful retry writes an **empty** private `<take>.txt` metadata-only finished marker (`0600`, no transcript text) **before** delivery and deletes the WAV on success; these markers are never pruned automatically (an old text sidecar from the old app is still respected as a finished marker). No successful live take writes a `.txt` marker. |
| `media-pause.json` | `0600` | Crash-safe MPRIS ticket written only while a dictation holds playing players; records each held player's bus name, identity, track title, how it was held (`paused` or `muted`) and the original volume for a mute. It is removed when players are released and recovered on the next start after a crash. The running-app door status exposes only player identity and `paused`/`muted` mode, never the bus name or title; the standalone `warp-scribe-cli media status --json` reads the ticket directly and can include bus name, title and hold/volume, so treat that output as private. |
| `onboarding.json` | `0600` | T32 first-run completion marker (`{version: 1, completed: true}`); no key, transcript or other user content. A missing, malformed or newer-version marker means "not completed" (the app always has a safe route back into setup); skipping/dismissing never marks it complete. |
| `cues/` | dir `0700` | Three generated tone WAVs (48 kHz mono 16-bit PCM, `0600`) synthesised on first use; no recorded audio and no committed binary assets. |
| `ipc.port`, `ipc.token` | `0600` | Loopback door endpoint on `127.0.0.1` with a fresh 32-byte random hex token per core run. Token is published first, port second, and both are removed on graceful quit. They are the app's own door files, not a Unix socket. |
| `instance.lock` | `0600` | Single-instance lock; the kernel releases it when the process ends, and a stale lock is recoverable by the next start. |
| `import-omarchy-scribe.json` | `0600` | One-time old-app import report: status, per-key outcomes/reasons, key outcome/source (never the key value), language resolution and notes that old history/audio were not imported. |
| `hyprland/warp-scribe.lua` | `0600` | The generated Right Alt snippet with the installed CLI path. The app writes only this file and never edits `~/.config/hypr/*`. |
| `~/.warp/logs/warpscribe-.log.<date>` | suite logging | Daily-rolling readable log lines: state and error sentences, never the API key or transcript text. The last transcript is kept in memory and is only printed intentionally as the `last_transcript` field of `status` / `status --json` (and shown in the bounded tray tooltip/overlay/UI); it is not written to the log or history by error paths. |

The installed addon files are user-owned:

- `$XDG_DATA_HOME/warp-scribe/fcitx5/libwarp_scribe_commit.so` and
  `warp_scribe_commit.conf` (the payload; `$XDG_DATA_HOME` defaults to
  `~/.local/share`);
- `$XDG_DATA_HOME/fcitx5/addon/warp_scribe_commit.conf` (the addon metadata
  fcitx5's default user data path reads);
- a user systemd drop-in for the discovered fcitx5 unit,
  `$XDG_CONFIG_HOME/systemd/user/<unit>.service.d/10-warp-scribe-addon.conf`,
  setting `FCITX_ADDON_DIRS` to the Warp Scribe payload plus the system
  directory (normally `/usr/lib/fcitx5`). The app runs `systemctl --user
  daemon-reload` after changing the drop-in and **never restarts fcitx5**.

The old `omarchy-scribe` tree under `~/.config/omarchy-scribe`,
`~/.local/share/omarchy-scribe`, `~/.local/state/omarchy-scribe` and the legacy
`~/.config/elevenlabs/api-key` are read-only import sources. Warp Scribe never
writes, moves or removes them, and never touches the old `/scribe` addon or its
service. See [Migration](#migration).

## History, usage and recovery

History is local text + metadata. Search is case-insensitive and
Turkish-lenient (`İ`, `I`, `ı`, `i` compare as `i`; search is newest-first);
the History view's Copy copies one entry's text to the clipboard, Delete
removes one entry, and the two-step clear (exact count; CLI `history clear
--yes` through the running app) clears the shared history document by writing
an empty versioned history — the CLI counts entries without `--yes` and never
removes the file itself. Usage sums stored durations for this month (UTC) and
all time without a network call; the History view shows the usage line. Old
history is not imported.

A failed take keeps its audio for `retry-last`; nothing retries automatically.
A retry sends the WAV to Scribe batch once, writes an **empty** `0600`
`<take>.txt` metadata-only finished marker (it contains no transcript text),
delivers at most once (in v0.1 the T06 clipboard-only route copies the text;
no synthetic paste is sent), records the recovered text in history when
history is enabled (once, with source `retry-last`; usage sums stored
entries), and deletes the WAV. A second retry of the same take is a quiet
no-op because the marker exists. Delete old markers in
`recordings/` if you no longer want them; an old text sidecar copied from the
old app is not rewritten by Warp Scribe. The old app's history and failed
audio are never imported; the import report records that skip.

## Migration

On the first start that finds old data, Warp Scribe runs a one-time read-only
import before loading its settings. It reads the old `config.toml`, key
sources and (for `language = "auto"`) the old desktop language file. It maps
direct old keys 1:1, renames `osd` to `show_popup`, resolves an old `auto`
language to an explicit code when the old language file is available, skips
`keep_audio` and `key_file` with reasons, reports unknown fields by name only,
and never imports old history or old audio. A malformed old config imports
nothing and records the parser error (line/column/message only; no source
values). It copies a usable old key into the new `0600` key file only when the
environment does not already provide one and new files do not require
confirmation. It never writes the old tree; the old config, key, history,
recordings and state remain byte-identical.

If new Warp Scribe settings already exist, the importer reports
`needs_confirmation` and writes nothing until explicitly confirmed; onboarding
and Settings → Diagnostics display that report, but no shipped UI/CLI action
currently invokes the core's confirmed-overwrite path (see
[Status and coverage](parity.md)). A written
report marks the one-time import complete; a malformed/failed report does not,
so it is retried once the old config is fixed. All outcomes are in
`~/.warp/scribe/import-omarchy-scribe.json`; no key value or transcript is in
the report.

## Clipboard

The v0.1 insertion path is the fcitx5 addon or, when no focus-token context
is available, the clipboard-only fallback:

- In `auto`, `live` (when context is lost) and `deferred` without a current
  target, the uncommitted text is copied with `wl-copy` (text via stdin) and
  reported as `copied`; no synthetic key chord is sent (`PASTE_FALLBACK_ENABLED
  = false`).
- Live typing does not use the clipboard while the token remains valid.
- `paste-last` and the History view's Paste action use the same target/token
  verified path: when the external target and focus token are still current
  it inserts once through the addon without touching the clipboard; otherwise
  it copies once to the clipboard with a safe reason (never both, never a
  synthetic paste).
- `clipboard = "keep"` (default) leaves the transcript on the Wayland
  clipboard. Whatever clipboard manager the desktop runs may record it.
  `clipboard = "restore"` and `paste_settle_ms` are inert in v0.1 because the
  clipboard-only route never pastes or restores; the setting remains for a
  future approved paste route.
- `wl-paste` is only needed for the restore path; it is not used in the
  clipboard-only route. Images and other clipboard types are never read,
  copied over or restored by Warp Scribe's text helpers.
- A failed copy sets `clipboard_failed` and keeps the failed WAV for retry so
  the text is not lost silently.
- Lost-live, focus-change, clipboard-copy and insertion-failed router notices
  are sent as generic desktop notifications (`notify-send`) with the fixed
  `Dictation notice` headline and no Retry action; failure notifications use
  `Dictation failed` with a Retry action when supported. Bodies are bounded,
  whitespace-collapsed safe sentences with no transcript, key, track title or
  window title. Nothing in the notification path leaves the machine.

The transcript also exists in memory in the core/controller (sending and
`last_transcript`), on screen in the overlay/main window, in the target
application, and in `history.json` when history is enabled. Retry `.txt`
markers no longer contain transcript text. Do not include transcripts, keys or
private `media status --json` output in bug reports.

## The API key

The key is plaintext at mode `0600` in `~/.warp/scribe/api-key` (or in
`$ELEVENLABS_API_KEY`). It is readable by the user, root, a compromised process
running as the user, and anything the user grants that access to. Treat it like
a password. `ApiKey`'s `Debug` output is redacted; the key is never printed by
`doctor`, `status`, `verify-key`, the importer report, errors, Settings or
onboarding (masked input, presence/source only after entry), or tests. The
Settings and onboarding key flow verifies a candidate in memory through the
background `PanelServices` seam before `key::store` writes `0600`; an
`ELEVENLABS_API_KEY` environment key is used directly and is never copied into
the key file. Tests
use fake keys. The opt-in live smoke test is excluded from automated runs and
requires `WARP_SCRIBE_LIVE_SMOKE=1` and a real environment key; it performs
only a free realtime handshake and prints no key or transcript.

Removing the local key file does not revoke the key at ElevenLabs; revoke it in
the ElevenLabs dashboard if it was exposed. To stop using a key in the
environment, unset `ELEVENLABS_API_KEY` in the session/systemd user environment
as well.

## The fcitx5 addon and the door

Warp Scribe's addon is user-owned and distinct from the old addon:

- addon id `warp_scribe_commit`, library `libwarp_scribe_commit.so`;
- D-Bus object `/warp_scribe`, interface
  `io.github.enginkirmaci.WarpScribe1`;
- methods include the identity/availability `Version`/probe, the focus-token
  methods `GetFocusToken`, `SetPreeditFor(token, text)`,
  `CommitStringFor(token, text)`, and legacy unguarded commit/preedit methods
  kept for compatibility (Warp Scribe's router uses the token-checked ones).

The old `/scribe` object and `io.github.omarchy.Scribe1` remain untouched and
coexist. The addon does not read keystrokes, surrounding text, the clipboard or
the focused window; it only writes the preedit/commit strings it is given and
reports the focused input-context token. Any process running as the same user
can call it over the session bus, the same trust boundary as fcitx5's own
controller and the suite's other same-user interfaces.

The core's door listens only on `127.0.0.1` on a random port and requires the
32-byte token from `~/.warp/scribe/ipc.token`, both files `0600`. It is a
same-user boundary (another process running as the same user can read the
files), not a cross-user service. It never contains a key, and the only
transcript field is the intentional `last_transcript` status field. The door
is removed on graceful quit; a stale endpoint from a crash grants nothing
because the next run uses a fresh token.

## Deleting local data

The suite's per-user uninstall removes exactly the files it installed (both
binaries, desktop entry, icons and the `share/warp-scribe` payload, including
its `LICENSE`/`NOTICE`) and leaves `~/.warp` alone:

```sh
warp-suite's bundle-install.sh --uninstall
# or from a suite checkout:
scripts/deploy/deploy.sh --uninstall
```

To remove Warp Scribe's own state as well, delete `~/.warp/scribe` (this
includes settings, key, history, recordings, cues, ticket, endpoint files,
import report and generated snippet) and remove the installed fcitx5 files
with `warp-scribe-cli addon uninstall` (owned payload, `.conf` and managed
drop-in only; never system directories). The old `omarchy-scribe` tree and its
service are never part of that removal; delete those yourself only if you no
longer use the old app. If you used the documented administrator fallback for
fcitx5, its system files are owned by the administrator/package manager, not
by Warp Scribe.
