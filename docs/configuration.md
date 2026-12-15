# Configuration

Warp Scribe keeps its settings, key, history and runtime files under
`~/.warp/scribe`; logs share `~/.warp/logs`. The configuration document is one
flat, snake_case JSON object:

```text
~/.warp/scribe/settings.json
```

It is written `0600` in a `0700` directory, atomically, and never contains the
API key (see [Privacy](privacy.md)).

> **Documentation status:** current documentation for v0.1 Linux (app baseline
> 0.1.35, commit `4c49a20`). See [Status and coverage](parity.md) for the current implementation
> status; all v0.1 implementation tasks through T34 (including T25 History
> view/re-paste and T30–T32 Settings/onboarding) are landed.

## Shape and defaults

`schema_version` is `1`. A missing file is valid and yields the defaults below.
Every field is optional; an unknown key written by a newer build survives the
next save, and a file with a newer `schema_version` is left untouched and
reported. Writes are private and atomic.

```json
{
  "schema_version": 1,
  "model": "scribe_v3_live",
  "language": "auto",
  "commit": "turn_prediction",
  "vad_silence_threshold_secs": 2.5,
  "keyterms": [],
  "secondary_languages": [],
  "filter_background_audio": false,
  "multilang_mode": false,
  "keepalive_interval_ms": 0,
  "reconnect_context": true,
  "inject": "auto",
  "live_preedit": true,
  "hold_live": true,
  "commit_timeout_ms": 500,
  "clipboard": "keep",
  "paste_settle_ms": 250,
  "show_popup": true,
  "tones": true,
  "pause_media": true,
  "max_session_secs": 600,
  "history": true,
  "history_retention_days": 30,
  "history_retention_entries": 1000,
  "start_at_login": true,
  "close_to_tray": true,
  "reduce_motion": false,
  "window_box": null
}
```

## Keys

| Key | Default | Accepted values | Effect |
|---|---|---|---|
| `model` | `"scribe_v3_live"` | 1–64 characters of letters, digits, `.`, `_` or `-` | Model requested for live dictation. If the server rejects it as an unavailable model, the client retries once with `scribe_v2_realtime`. Batch retries use `scribe_v3`, then `scribe_v2`. |
| `language` | `"auto"` | `"auto"` or a 2–3 letter code such as `"tr"`, `"de"` | Language sent to Scribe. `auto` omits the language field and lets the service detect it. The one-time importer may turn an old `language = "auto"` into an explicit code when the old desktop language is known. |
| `commit` | `"turn_prediction"` | `"turn_prediction"`, `"vad"`, `"manual"` | Realtime commit strategy. `turn_prediction` lets Scribe v3 Live decide when a turn ends; the voice-activity detector remains a fallback. The `scribe_v2_realtime` fallback is sent `vad` instead. Warp Scribe sends an explicit commit when a take stops, so `manual` still yields a final segment. |
| `vad_silence_threshold_secs` | `2.5` | finite number `0.192`–`3.0` | Silence in seconds at which the server commits a segment if turn prediction has not done so. Values outside the range are clamped on load with a warning and refused when edited. |
| `keyterms` | `[]` | at most 100 terms of at most 50 characters, 1000 characters total | Vocabulary the recognizer should favour (names, products, jargon). Sent only when non-empty; a non-empty list incurs the API's keyterm surcharge for audio transcribed while it applies. CLI/UI list edits are comma-separated. |
| `secondary_languages` | `[]` | up to 10 two- or three-letter codes | Additional languages expected besides `language`, sent as repeated `secondary_languages` so detection stays near the intended set. Duplicates are dropped; invalid codes are refused on edit and dropped with a warning on load. |
| `filter_background_audio` | `false` | boolean | Ask the server's voice-activity detector to ignore nearby conversations and ambient noise. Scribe v3 Live only; omitted on the fallback model. |
| `multilang_mode` | `false` | boolean | Follow speakers who switch language mid-sentence, each language in its own script. Scribe v3 Live only; omitted on the fallback model. |
| `keepalive_interval_ms` | `0` | `0` (off) or `500`–`10000` | Ask the server for a keepalive partial on an otherwise quiet connection; useful behind proxies that close idle sockets. Scribe v3 Live only. |
| `reconnect_context` | `true` | boolean | When the realtime socket drops mid-take, reconnect and send the last 50 characters already shown as `previous_text` so the sentence continues. Audio captured while the socket is down is replayed (up to two seconds). `false` reconnects without context. A take allows two reconnects before failing and keeping its WAV. |
| `inject` | `"auto"` | `"auto"`, `"live"`, `"deferred"` | How text reaches the focused app. See [Injection modes and focus safety](#injection-modes-and-focus-safety). |
| `live_preedit` | `true` | boolean | Show the volatile partial transcript as underlined fcitx5 preedit while speaking. `false` still commits final segments live but shows no preedit. |
| `hold_live` | `true` | boolean | Allow live typing for the push-to-talk `start`/`stop` pair. `false` makes that pair record and insert the text at stop; `toggle` remains live-capable. With `inject = "live"` and `hold_live = false`, live is disabled for the push-to-talk pair (`live_disabled`) and the transcript is copied. |
| `commit_timeout_ms` | `500` | `100`–`5000` | How long one fcitx5 addon D-Bus call may take before it is reported as `commit_failed`. Values outside the range are clamped on load with a warning and refused when edited. |
| `clipboard` | `"keep"` | `"keep"`, `"restore"` | Clipboard policy for the paste path. In v0.1 the approved T06 route is clipboard-only, so the transcript is left on the clipboard and `restore` is inert (no paste or restore is attempted); see [Injection modes and focus safety](#injection-modes-and-focus-safety). |
| `paste_settle_ms` | `250` | non-negative integer | Delay around a paste in the old paste path. Reserved: under the v0.1 clipboard-only route no synthetic paste is sent, so this value is not used. |
| `show_popup` | `true` | boolean | Show the live overlay for preparing, listening, transcribing, done, copied, no-speech and error states. `false` prevents overlay creation for all states; the tray and main window still carry state. This is the old `osd` setting renamed. |
| `tones` | `true` | boolean | Play the generated start/stop/error tone cues. A missing `pw-play` is non-fatal. |
| `pause_media` | `true` | boolean | Pause playing MPRIS media while a dictation runs and give it back afterwards; players that cannot pause are muted. `false` disables pausing, but a leftover crash ticket is still recovered on start. |
| `max_session_secs` | `600` | positive integer seconds | Stop recording at this limit even if the hold key was not released. The take is still transcribed. `0` is replaced by the default on load and refused when edited. |
| `history` | `true` | boolean | Append each finished dictation to `~/.warp/scribe/history.json` (text + metadata, never audio paths). `false` stops new writes and leaves the file alone; clearing is a separate action. |
| `history_retention_days` | `30` | `1`–`3650` | Entries older than this are dropped when history is written. Out-of-range values on load reset to the default with a warning. |
| `history_retention_entries` | `1000` | `1`–`100000` | Maximum entries kept, newest first. Out-of-range values on load reset to the default with a warning. |
| `start_at_login` | `true` | boolean | Write/remove the FreeDesktop autostart entry at `$XDG_CONFIG_HOME/autostart/warp-scribe.desktop`, which starts the GUI with `--background`. Takes effect live when changed through the app. |
| `close_to_tray` | `true` | boolean | Closing the main window leaves the tray and core running. `false` makes closing it take the explicit quit path. |
| `reduce_motion` | `false` | boolean | Shared family motion switch: the overlay skips animation and snaps to the current state. |
| `window_box` | `null` | `{ "x": int, "y": int, "w": int, "h": int }` or `null` | Remembered main-window box. A box below the suite's 640×480 floor is dropped; origins are clamped to ±65536 and sides to 16384. Internal window state, not part of the editable settings list. |

The editable fields (also accepted by the settings API and
`warp-scribe-cli settings set`) are the 14 old panel fields — `model`,
`language`, `commit`, `vad_silence_threshold_secs`, `keyterms`,
`filter_background_audio`, `multilang_mode`, `secondary_languages`,
`keepalive_interval_ms`, `reconnect_context`, `inject`, `show_popup`, `tones`
and `pause_media` — plus `live_preedit`, `hold_live`, `commit_timeout_ms`,
`clipboard`, `paste_settle_ms`, `max_session_secs`, `history`,
`history_retention_days`, `history_retention_entries`, `start_at_login`,
`close_to_tray` and `reduce_motion`. `keep_audio`, `key_file` and the old
`osd` name are not settings here.

## Recognizer options

`model`, `language`, `commit`, `vad_silence_threshold_secs`, `keyterms`,
`secondary_languages`, `filter_background_audio`, `multilang_mode`,
`keepalive_interval_ms` and `reconnect_context` describe what Scribe hears and
how it segments speech:

- `language = "auto"` sends no language hint. Set a code when the audio is
  reliably one language; use `secondary_languages` to keep detection close to
  a mixed set. Secondary languages narrow detection; they are not a
  translation feature.
- `keyterms` bias names and jargon. The realtime endpoint accepts 100 terms of
  at most 50 characters and 1000 characters in total. Retry uses the batch
  endpoint, where Scribe's batch limits apply; Warp Scribe reuses the same list.
- `multilang_mode` follows a mid-sentence switch and transcribes each language
  in its own script; it is off by default because it can also make short
  foreign-sounding background speech easier to transcribe.
- `filter_background_audio` asks the voice-activity detector to ignore nearby
  conversations, at the cost of possibly dropping a very quiet speaker.
- `keepalive_interval_ms` is only useful behind a proxy that closes idle
  sockets; Scribe already receives continuous audio.
- `commit = "turn_prediction"` avoids cutting a sentence at the first short
  pause. If you choose `commit = "vad"`, `vad_silence_threshold_secs` is the
  only commit trigger, so a lower value such as `1.0` commits sooner.

Scribe Realtime is the live path. Scribe batch is used for the failure
recovery path (`retry-last`) and `transcribe --file --mode batch` (the default
of `transcribe` is realtime); both choose `scribe_v3` first and fall back to
`scribe_v2` when the account rejects the model. `verify-key` and
`doctor --online` use a
realtime `session_started` handshake with no audio upload; they are not a
batch or audio-upload request.

## Injection modes and focus safety

Warp Scribe has one provider (ElevenLabs Scribe) and two input paths: the
focus-token-checked fcitx5 addon and a clipboard fallback.

| `inject` | With a focused fcitx5 input context | Without one / when live fails |
|---|---|---|
| `auto` (default) | Live preedit and committed segments through the token. | Record; at stop insert once through the token if the same target still has a fresh token, otherwise copy the text (clipboard-only). |
| `live` | Live only. | Never paste. On missing context or addon/focus failure, copy the transcript (or the uncommitted remainder) once and report the state. |
| `deferred` | Record the whole text and insert it once at stop through the token if it is still current; otherwise copy. | Same token-checked insertion or clipboard-only copy. |

Live insertion uses the focus token from the addon (`GetFocusToken`,
`SetPreeditFor`, `CommitStringFor`): the token is captured at take start and
checked inside fcitx5's event loop for every commit/preedit, so a focus move
never retargets a commit. Warp Scribe's own windows are never injection
targets.

**T06 owner-approved fallback (Option A, 2026-12-15):** for v0.1,
no-input-context and focus-loss cases are **clipboard-only**. The guarded
generic paste prototype remains compiled behind a disabled seam
(`PASTE_FALLBACK_ENABLED = false`) and is never called. No synthetic key chord
is sent. The transcript is copied with `wl-copy` (text on stdin, so long text
and leading dashes are safe) and the tray/main window/overlay reports the
state. Consequently:

- `clipboard = "keep"` leaves the transcript on the clipboard. `restore` and
  `paste_settle_ms` are inert in v0.1 because there is no paste/restore step.
- A live take that loses the target after some text was committed copies only
  the uncommitted remainder (once); already committed text is not repeated.
- `retry-last` tries the paste seam once, which refuses under the T06 route,
  then copies the recovered text once; it never pastes twice. The recovered
  text is recorded in history when history is enabled (once, with source
  `retry-last`; usage reflects the stored entries).

Stable injection/status names are `addon_missing`, `fcitx_down`,
`focus_lost`, `commit_failed`, `paste_failed`, `clipboard_failed` and
`live_disabled`; the door snapshot's `last_outcome` is `committed`, `copied`
or `nothing`.

## Changing values

When the app is idle, settings edits made through the app (settings panes or
the core's settings command) validate the whole document, save it atomically
and apply live: model/language/commit/VAD/keyterms/reconnect affect the next
take; `inject`, `live_preedit`, `hold_live`, `commit_timeout_ms`, `clipboard`
and `paste_settle_ms` affect the router; history retention affects the next
history write; `tones`, `pause_media`, `show_popup`, `reduce_motion` and
`start_at_login` take effect live through the controller/host. During a take
only `keyterms` is accepted and forwarded to the live session; every other key
is refused with a sentence and leaves the running configuration and file
unchanged. A rejected value changes nothing.

The Settings UI (T30–T31) has General, Dictation, Injection, History, Feedback
and Diagnostics sections covering the fields above plus the shared suite text
size/palette controls, the API-key verify/store flow, the held-media-player
list with Resume media, the read-only doctor checks and the import report.
The History pane links to the full History view (newest-first list,
Turkish-lenient search, selectable detail with metadata, Copy, target-verified
Paste, Delete, two-step exact-count clear and usage line).
The Injection pane carries explicit T06 Option A labels: `clipboard = restore`
and `paste_settle_ms` are marked guarded-paste-only/currently inert because no
synthetic paste or restore is attempted in v0.1.

Editing `settings.json` by hand while the app is running is not watched:
restart Warp Scribe (or change it through the app) to load the file. Malformed
JSON, an unknown enum value or a newer `schema_version` does not crash startup:
the app reports a readable warning and runs with defaults while leaving the
file untouched (a newer schema is never overwritten). Doctor reports the same
config problem. A malformed file is not repaired automatically.

`warp-scribe-cli config path|check` is standalone; `settings [--json]`,
`settings get [--json]` and `settings set <key> <value>... [--json]` require the
running app (T34) and validate,
write atomically and apply live; only `keyterms` is accepted mid-take. See
[CLI reference](cli.md) and [Status and coverage](parity.md). `history clear`
(count/confirm via `--yes`) and `paste-last [--id]` (target/token-verified
insert or clipboard-copy fallback) are also app-required T34 commands.

## Key precedence and storage

The ElevenLabs API key is resolved in this order:

1. `$ELEVENLABS_API_KEY` in the app/CLI environment;
2. `~/.warp/scribe/api-key` (`0600`, directory `0700`).

The key file is plaintext, readable by the user and anything running as that
user. A key file readable by group/other still loads with a warning naming the
file and mode; its value is never printed. The key value never appears in
settings, the import report, logs, doctor output, status output or errors. It
is trimmed when read and written with a trailing newline. The old app's
`key_file`, `~/.config/omarchy-scribe/api-key` and legacy
`~/.config/elevenlabs/api-key` are **import sources only** and are never
written by Warp Scribe. The importer copies a usable old key into the new
key file only when the environment does not already provide one and explicit
confirmation is not needed for an existing new key.

The Settings → General pane and first-run onboarding (T30–T32) provide the
key flow: enter a new key in a masked field; **Verify & save** verifies it in
memory with the free realtime handshake (no audio upload) through the
background `PanelServices` seam and only then calls `key::store` (`0600`). A
rejected key leaves the existing key/file untouched and is never echoed;
**Verify current key** checks the existing environment/file key. An
`$ELEVENLABS_API_KEY` key is reported as present and used directly, never
copied into the key file, and the value is never displayed after entry. The
CLI `settings get`/`set` reports only key presence and does not change the
key; `warp-scribe-cli verify-key`, `doctor --online` and `config check` remain
available (the first two upload no audio; `config check` never prints the
value).

## Validation and recovery

- On load, out-of-range values are clamped or reset with warnings matching the
  old app's ranges: VAD `0.192`–`3.0`; commit timeout `100`–`5000` ms; keyterms
  100 terms/50 chars/1000 chars; secondary languages at most 10; keepalive `0`
  or `500`–`10000`; history retention days `1`–`3650` and entries
  `1`–`100000`; `max_session_secs` positive; window box floor/clamp rules. The
  warnings name the file and value but never a key.
- `settings.json` and `history.json` are `0600` in a `0700` directory. The
  suite store preserves unknown top-level keys on save. History's corrupt or
  unknown-version file is copied aside to `history.json.bak` and an empty
  history starts; history entries contain text and metadata only and never an
  audio path.
- Edits through the settings API validate all keys first; if any key fails,
  none are written. A newer `schema_version` is left byte-identical.

## Data files

The full local layout, modes and retention are in [Privacy](privacy.md). At a
glance, `~/.warp/scribe` holds `settings.json`, `history.json`, `api-key`,
`recordings/` (private WAV spool and empty retry `<take>.txt` markers),
`media-pause.json`, `onboarding.json`,
`cues/` (generated tone WAVs), `ipc.port`/`ipc.token`, `instance.lock`,
`import-omarchy-scribe.json` and `hyprland/warp-scribe.lua`; logs go to
`~/.warp/logs`. The installed fcitx5 payload lives separately at
`$XDG_DATA_HOME/warp-scribe/fcitx5` (normally `~/.local/share/warp-scribe/fcitx5`),
with its `.conf` copied to `$XDG_DATA_HOME/fcitx5/addon/`.
