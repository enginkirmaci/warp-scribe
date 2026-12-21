# Configuration

Warp Scribe keeps its settings, key, history and runtime files under
`~/.warp/scribe`; logs share `~/.warp/logs`. The configuration document is one
flat, snake_case JSON object:

```text
~/.warp/scribe/settings.json
```

It is written `0600` in a `0700` directory, atomically, and never contains the
API key (see [Privacy](privacy.md)).

> **Documentation status:** current documentation for the v0.1.42 Linux
> release, plus the local Whisper Medium dictation engine and the selectable
> Live/Batch dictation mode implemented in the current checkout (not part of
> the published v0.1.42 assets). See [Status and coverage](parity.md) for the
> release status and documented differences.

## Shape and defaults

`schema_version` is `1`. A missing file is valid and yields the defaults below.
Every field is optional; an unknown key written by a newer build survives the
next save, and a file with a newer `schema_version` is left untouched and
reported. Writes are private and atomic.

```json
{
  "schema_version": 1,
  "engine": "elevenlabs",
  "fallback_to_local": false,
  "dictation_mode": "live",
  "batch_no_verbatim": true,
  "batch_numbers_format": "digits",
  "batch_tag_audio_events": false,
  "model": "scribe_v3_live",
  "language": "auto",
  "whisper_language": "auto",
  "whisper_model": "medium_q8_0",
  "whisper_threads": "auto",
  "whisper_beam": 5,
  "whisper_adaptive_audio_ctx": false,
  "whisper_device": "cpu",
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
  "shortcut": "right-alt",
  "window_box": null
}
```

The example shows the Linux default for `shortcut`; on Windows the default is
`ctrl+shift+space` (see the `shortcut` row below).

## Keys

| Key | Default | Accepted values | Effect |
|---|---|---|---|
| `engine` | `"elevenlabs"` | `"elevenlabs"`, `"whisper"` | Dictation engine. `elevenlabs` is the cloud Scribe path; `whisper` is the in-process local Whisper engine (selectable pinned model). See [Local Whisper Medium engine](#local-whisper-medium-engine). |
| `fallback_to_local` | `false` | boolean | Only meaningful while `engine = "elevenlabs"`: allow a failed take's retry (UI Retry / `retry-last`) to use the verified local model instead of cloud batch. Off by default; see [Retry fallback](#retry-fallback). |
| `dictation_mode` | `"live"` | `"live"`, `"batch"` | How a take is transcribed. `live` streams audio to the selected engine while you speak (the default). `batch` records the whole take to the private WAV spool and transcribes it once after stop: cloud Scribe batch (`scribe_v3`, then `scribe_v2` on a model refusal) with `language`, `keyterms` and the three batch options, or the local whole-WAV final-beam path. Batch has no live partial, preedit or live insertion; see [Dictation modes](#dictation-modes). |
| `batch_no_verbatim` | `true` | boolean | Scribe batch: send `no_verbatim` so filler words, repetitions and false starts are dropped, and strip leftover standalone hesitation sounds such as `eee` / `ııı` from the returned batch transcript. On by default. Scribe-only; ignored by the local engine. |
| `batch_numbers_format` | `"digits"` | `"digits"`, `"words"` | Scribe batch: send `numbers_format` as digits (default) or words. Scribe v3 honours it; the `scribe_v2` fallback ignores it. Scribe-only; ignored by the local engine. |
| `batch_tag_audio_events` | `false` | boolean | Scribe batch: send `tag_audio_events` to tag non-speech audio events such as `[laughter]` in the transcript. Off by default so transcripts stay clean. Scribe-only; ignored by the local engine. |
| `model` | `"scribe_v3_live"` | 1–64 characters of letters, digits, `.`, `_` or `-` | Scribe model requested for live cloud dictation (`dictation_mode = "live"`). If the server rejects it as an unavailable model, the client retries once with `scribe_v2_realtime`. Cloud batch dictation and cloud batch retries always use `scribe_v3`, then `scribe_v2` on a model refusal, regardless of this value. Stored but unused while `engine = "whisper"`, whose model is selected by `whisper_model`. |
| `language` | `"auto"` | `"auto"` or a 2–3 letter code such as `"tr"`, `"de"` | ElevenLabs Scribe language. `auto` omits the language field and lets the service detect it; a fixed code is sent as `language_code`. This setting is separate from `whisper_language`; switching engines never rewrites the other value. Warp Scribe never resolves it from a desktop language file. |
| `whisper_language` | `"auto"` | `"auto"` or a 2–3 letter code such as `"tr"`, `"de"` | Local Whisper language. `auto` lets Whisper detect the language and transcribe with it; a fixed code pins it. This setting is separate from the ElevenLabs `language` and is also used for a retry that falls back to the local engine. |
| `whisper_model` | `"medium_q8_0"` | `"medium_q8_0"`, `"medium_q5_0"`, `"large_v3_turbo_q5_0"`, `"small_q8_0"` | Local Whisper model. Medium q8_0 is the original default and accuracy baseline. For better performance on a slow 15 W laptop the recommended order is Medium q5_0 (less memory traffic, close accuracy), then Small q8_0 (fastest, clearly less accurate); Large v3 Turbo q5_0 has the heaviest encoder and is usually slower on short takes but is the accuracy choice for long recordings. See [Local Whisper Medium engine](#local-whisper-medium-engine). |
| `whisper_threads` | `"auto"` | `"auto"` or 1–16 | Local inference worker threads. `auto` uses all logical CPUs capped at 16. On hybrid 15 W U-series laptops (for example i7-1355U: 2 P-cores + 8 E-cores) 6–8 threads is the recommended starting point for better performance, because auto's 12 can oversubscribe the cores and hit the thermal limit. Applies to the next take. |
| `whisper_beam` | `5` | 1–8 | Beam search width for local final segments. 1–2 is the recommended speed setting on a slow CPU; 5 favours accuracy. Live previews always use beam 1. Applies to the next take. |
| `whisper_adaptive_audio_ctx` | `false` | `true`/`false` | When true, a local take shorter than 30 s encodes only as much audio as it contains plus a small margin instead of the full 30 s window: recommended for better performance on short batch takes (about 3x less encoder work on 5–10 s audio) with a slight accuracy risk on very short clips. Takes longer than 30 s are chunked by whisper.cpp and are unaffected. Applies to the next take. |
| `whisper_device` | `"cpu"` | `"cpu"`, `"vulkan"` | Local compute device. CPU is the default and most reliable. Vulkan runs on the GPU (the integrated Intel Iris Xe/UHD on such laptops) only when the app was built with the optional `vulkan` feature; on a 15 W U-series laptop the iGPU shares memory bandwidth and the power budget with the CPU, so it may be faster or slower than CPU. The engine falls back to CPU when Vulkan is not compiled in or the GPU context cannot be created. Applies to the next take. |
| `commit` | `"turn_prediction"` | `"turn_prediction"`, `"vad"`, `"manual"` | Scribe Realtime commit strategy. `turn_prediction` lets Scribe v3 Live decide when a turn ends; the voice-activity detector remains a fallback. The `scribe_v2_realtime` fallback is sent `vad` instead. Warp Scribe sends an explicit commit when a take stops, so `manual` still yields a final segment. Live-mode Scribe only; no effect in batch mode or on the local engine, which uses its fixed silence/25 s segmentation. |
| `vad_silence_threshold_secs` | `2.5` | finite number `0.192`–`3.0` | Scribe Realtime silence in seconds at which the server commits a segment if turn prediction has not done so. Values outside the range are clamped on load with a warning and refused when edited. Live-mode Scribe only; no effect in batch mode or on the local engine. |
| `keyterms` | `[]` | at most 100 terms of at most 50 characters, 1000 characters total | Vocabulary the recognizer should favour (names, products, jargon). For Scribe, sent only when non-empty and a non-empty list incurs the API's keyterm surcharge for audio transcribed while it applies. For Whisper, passed as prompt/hotwords (with the last 30 normalized context words) and no cloud surcharge applies. CLI/UI list edits are comma-separated. |
| `secondary_languages` | `[]` | up to 10 two- or three-letter codes | Additional Scribe languages expected besides `language`, sent as repeated `secondary_languages` so detection stays near the intended set. Duplicates are dropped; invalid codes are refused on edit and dropped with a warning on load. Live-mode Scribe only; no effect in batch mode or on the local engine. |
| `filter_background_audio` | `false` | boolean | Ask Scribe's voice-activity detector to ignore nearby conversations and ambient noise. Scribe v3 Live only; omitted on the fallback model. No effect in batch mode or on the local engine. |
| `multilang_mode` | `false` | boolean | Follow speakers who switch language mid-sentence, each language in its own script. Scribe v3 Live only; omitted on the fallback model. No effect in batch mode or on the local engine. |
| `keepalive_interval_ms` | `0` | `0` (off) or `500`–`10000` | Ask the server for a keepalive partial on an otherwise quiet connection; useful behind proxies that close idle sockets. Scribe v3 Live only. No effect in batch mode or on the local engine. |
| `reconnect_context` | `true` | boolean | Scribe Realtime only: when the realtime socket drops mid-take, reconnect and send the last 50 characters already shown as `previous_text` so the sentence continues. Audio captured while the socket is down is replayed (up to two seconds). `false` reconnects without context. A take allows two reconnects before failing and keeping its WAV. Live mode only; the local engine has no network session to reconnect. |
| `inject` | `"auto"` | `"auto"`, `"live"`, `"deferred"`, `"clipboard"`, `"overlay"` | How text reaches the focused app. `clipboard` never types or pastes: it records the take and copies the finished transcript once at stop (recommended on Windows to avoid synthetic input). `overlay` copies the same way and shows the transcript on an interactive overlay with Copy and New dictation actions; after `overlay_collapse_secs` it collapses to a persistent microphone button. The microphone is visible at startup whenever overlay is selected and returns whenever the overlay is idle. Hover never opens it: click the idle microphone to start dictation, click a collapsed result microphone to expand the card again, on Windows drag it to move the overlay elsewhere on screen (Linux layer-shell drag is not implemented), and use New dictation to start a new take. While overlay-mode dictation is recording, the card shows a right-hand X for both cloud and local engines; clicking it cancels the take immediately without transcribing, copying or recording history and returns to the standby microphone. With the local Whisper engine, the Transcribing… card also has a right-hand X that cancels finalisation without copying or recording history. See [Injection modes and focus safety](#injection-modes-and-focus-safety). In batch mode `auto`/`live`/`deferred` take the deferred end-of-take path; `clipboard`/`overlay` stay copy-only. |
| `live_preedit` | `true` | boolean | Show the volatile partial transcript as underlined fcitx5 preedit while speaking. `false` still commits final segments live but shows no preedit. Ignored in batch mode. |
| `hold_live` | `true` | boolean | Allow live typing for the push-to-talk `start`/`stop` pair. `false` makes that pair record and insert the text at stop; `toggle` remains live-capable. With `inject = "live"` and `hold_live = false`, live is disabled for the push-to-talk pair (`live_disabled`) and the transcript is copied. Ignored in batch mode and in `clipboard`/`overlay` modes. |
| `commit_timeout_ms` | `500` | `100`–`5000` | How long one fcitx5 addon D-Bus call may take before it is reported as `commit_failed`. Values outside the range are clamped on load with a warning and refused when edited. |
| `clipboard` | `"keep"` | `"keep"`, `"restore"` | Clipboard policy for the paste path. In v0.1 the approved T06 route is clipboard-only, so the transcript is left on the clipboard and `restore` is inert (no paste or restore is attempted); see [Injection modes and focus safety](#injection-modes-and-focus-safety). |
| `paste_settle_ms` | `250` | non-negative integer | Delay around a paste in the old paste path. Reserved: under the v0.1 clipboard-only route no synthetic paste is sent, so this value is not used. |
| `show_popup` | `true` | boolean | Show the overlay for preparing, listening, transcribing, done, copied, no-speech and error states, and the interactive result/microphone in `overlay` mode. `false` prevents overlay creation for all states; `overlay` still auto-copies the transcript, but the tray and main window carry state instead of the interactive overlay. This is the old `osd` setting renamed. |
| `overlay_collapse_secs` | `8` | `2`–`120` seconds | Seconds a finished `inject = "overlay"` card stays expanded before it collapses to the persistent microphone button. The microphone is also shown at startup while overlay mode is selected. Hovering never expands it and never postpones the timeout; clicking the idle microphone starts dictation, clicking a collapsed result microphone expands the result card again, dragging the microphone on Windows repositions the overlay (Linux layer-shell drag is not implemented), and New dictation starts a new take. Out-of-range values are clamped on load with a warning and refused when edited. |
| `tones` | `true` | boolean | Play the generated start/stop/error tone cues. A missing `pw-play` is non-fatal. |
| `pause_media` | `true` | boolean | Pause playing MPRIS media while a dictation runs and give it back afterwards; players that cannot pause are muted. `false` disables pausing, but a leftover crash ticket is still recovered on start. |
| `max_session_secs` | `600` | positive integer seconds | Stop recording at this limit even if the hold key was not released. The take is still transcribed. `0` is replaced by the default on load and refused when edited. |
| `history` | `true` | boolean | Append each finished dictation to `~/.warp/scribe/history.json` (text + metadata, never audio paths). `false` stops new writes and leaves the file alone; clearing is a separate action. |
| `history_retention_days` | `30` | `1`–`3650` | Entries older than this are dropped when history is written. Out-of-range values on load reset to the default with a warning. |
| `history_retention_entries` | `1000` | `1`–`100000` | Maximum entries kept, newest first. Out-of-range values on load reset to the default with a warning. |
| `start_at_login` | `true` | boolean | Write/remove the FreeDesktop autostart entry at `$XDG_CONFIG_HOME/autostart/warp-scribe.desktop`, which starts the GUI with `--background`. Takes effect live when changed through the app. |
| `close_to_tray` | `true` | boolean | Closing the main window leaves the tray and core running. `false` makes closing it take the explicit quit path. |
| `reduce_motion` | `false` | boolean | Shared family motion switch: the overlay skips animation and snaps to the current state. |
| `shortcut` | Linux `"right-alt"`; Windows `"ctrl+shift+space"` | Linux: `right-alt`, a bare `f1`–`f24`/navigation key, or `ctrl`/`alt`/`shift`/`super` plus one key (`ctrl+shift+space`, `f9`, `alt+space`). Windows: the same except `right-alt` and `super`/Win combinations are refused | Selectable global dictation shortcut. On Windows the app uses only `RegisterHotKey` on a dedicated thread (`MOD_NOREPEAT`): one press starts dictation and the next press stops it; there is no low-level keyboard hook, no hold-to-talk and no AltGr handling. A registration failure (for example a combination already reserved by Windows or another app) is shown in the Settings row. On Linux `right-alt` keeps the layout-aware, non-consuming snippet and any other value is a consuming hold bind; changing it regenerates the app's Hyprland snippet and the owner reloads Hyprland. Single printable keys (letters, digits, space, tab, enter, escape, backspace) and modifier-only shortcuts other than `right-alt` are refused. The stored value is normalized lowercase in `ctrl`, `alt`, `shift`, `super` order. Settings → General → Dictation shortcut records a combination and resets to the platform default. |
| `window_box` | `null` | `{ "x": int, "y": int, "w": int, "h": int }` or `null` | Remembered main-window box. A box below the suite's 640×480 floor is dropped; origins are clamped to ±65536 and sides to 16384. Internal window state, not part of the editable settings list. |

The editable fields (also accepted by the settings API and
`warp-scribe-cli settings set`) are the 14 old panel fields — `model`,
`language`, `commit`, `vad_silence_threshold_secs`, `keyterms`,
`filter_background_audio`, `multilang_mode`, `secondary_languages`,
`keepalive_interval_ms`, `reconnect_context`, `inject`, `show_popup`, `tones`
and `pause_media` — plus `live_preedit`, `hold_live`, `commit_timeout_ms`,
`clipboard`, `paste_settle_ms`, `max_session_secs`, `history`,
`history_retention_days`, `history_retention_entries`, `start_at_login`,
`close_to_tray`, `reduce_motion`, `shortcut`, `engine`, `fallback_to_local`,
`dictation_mode`, `batch_no_verbatim`, `batch_numbers_format`,
`batch_tag_audio_events`, `whisper_language`, `whisper_model`, `whisper_threads`,
`whisper_beam`, `whisper_adaptive_audio_ctx`, `whisper_device` and
`overlay_collapse_secs`: 40 keys in total (`FIELDS`). `keep_audio`,
`key_file` and the old `osd` name are not settings here.

## Recognizer options

`engine` chooses the dictation engine: `elevenlabs` (the default cloud path)
or `whisper` (the local model, described under
[Local Whisper Medium engine](#local-whisper-medium-engine)). The Scribe
live-only settings are `model`, `commit`, `vad_silence_threshold_secs`,
`secondary_languages`, `filter_background_audio`, `multilang_mode`,
`keepalive_interval_ms` and `reconnect_context`; they have no effect in
`dictation_mode = "batch"` or while `engine = "whisper"`, and the Settings
pane hides them in both cases. The Scribe batch settings are
`batch_no_verbatim`, `batch_numbers_format` and `batch_tag_audio_events`;
they apply only to cloud batch requests and the local engine ignores them.
`language` is the ElevenLabs language and `whisper_language` is the local
Whisper language; `keyterms` applies to both engines and both modes.

For the cloud engine, the Scribe recognizer options describe what Scribe hears
and how it segments speech:

- `language = "auto"` sends no language hint. Set a code when the audio is
  reliably one language; use `secondary_languages` to keep detection close to
  a mixed set. Secondary languages narrow detection; they are not a
  translation feature.
- `keyterms` bias names and jargon. The realtime endpoint accepts 100 terms of
  at most 50 characters and 1000 characters in total. Batch dictation, retry
  and `transcribe --file --mode batch` use the batch endpoint, where Scribe's
  batch limits apply; Warp Scribe reuses the same list.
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

For the cloud engine, Scribe Realtime is the live path. Scribe batch is used
for `dictation_mode = "batch"`, the failure recovery path (`retry-last`) and
`transcribe --file --mode batch` (the default of `transcribe` is realtime);
each batch request chooses `scribe_v3` first and falls back to `scribe_v2`
when the account rejects the model. `verify-key` and `doctor --online` use a
realtime `session_started` handshake with no audio upload; they are not a
batch or audio-upload request. They remain cloud key checks regardless of the
selected engine.

## Dictation modes

`dictation_mode` selects how a take is transcribed:

- **`live` (default):** audio streams to the selected engine while you speak;
  the overlay shows the live partial and committed text is inserted as it
  arrives, subject to `inject`, `live_preedit` and `hold_live`. This is the
  only mode in which those live controls have an effect.
- **`batch`:** the whole take is recorded to the private WAV spool and
  transcribed once after stop. There is no live partial, preedit or live
  insertion. Cloud Scribe posts the finished WAV to Scribe batch; local
  Whisper runs the whole-WAV final-beam path. The finished transcript is
  delivered once at stop through the target-guarded deferred path:
  `inject = "auto"`, `"live"` and `"deferred"` all behave as deferred, and
  `inject = "live"` never live-types; `inject = "clipboard"` and `"overlay"`
  copy the finished transcript once at stop without typing (overlay also shows
  the interactive result card). Media pause, tones, `max_session_secs`,
  history and spool semantics are unchanged: a successful or empty take
  deletes its WAV and a failed take keeps it for `retry-last`. History and
  status record the model as `scribe_v3` for cloud batch (the configured
  `model` is not used) and the selected local model id for local batch; a cloud retry
  records the batch model that actually produced its transcript (`scribe_v3`,
  or `scribe_v2` after the fallback).

Cloud batch sends `language` (omitted when `auto`), `keyterms`, `no_verbatim`
when `batch_no_verbatim` is true, `numbers_format` from
`batch_numbers_format` and `tag_audio_events` from `batch_tag_audio_events`.
The defaults keep the batch benefits on: `batch_no_verbatim = true`,
`batch_numbers_format = "digits"` and `batch_tag_audio_events = false`.
Scribe v3 honours `numbers_format`; the `scribe_v2` fallback ignores it. These
three options are Scribe-only and the local engine ignores them.
`transcribe --file --mode batch` and `retry-last` use the same batch options
from settings; retry additionally applies `fallback_to_local` only to a
failed take's retry, as described under [Retry fallback](#retry-fallback).
The cloud path sends `language`; the local engine's batch path uses
`whisper_language` (a local retry fallback also uses `whisper_language`).

## Local Whisper Medium engine

`engine = "whisper"` runs a pinned Whisper model in-process through
whisper.cpp; it needs no API key, uses no cloud credits and never sends
dictation audio to the network. Select the engine in Settings → Dictation,
the onboarding engine choice, or with `warp-scribe-cli settings set engine
whisper` while the app is running. An idle change applies to the next take;
during a take only `keyterms` may change.

- **Models and files:** four pinned whisper.cpp ggml files are selectable with
  `whisper_model`, all under `~/.warp/scribe/models/`:
  - `medium_q8_0` (default): `ggml-medium-q8_0.bin`, 823,369,779 bytes,
    SHA-256 `42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502`.
  - `medium_q5_0`: `ggml-medium-q5_0.bin`, 539,212,467 bytes,
    SHA-256 `19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f`.
  - `large_v3_turbo_q5_0`: `ggml-large-v3-turbo-q5_0.bin`, 574,041,195 bytes,
    SHA-256 `394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2`.
  - `small_q8_0`: `ggml-small-q8_0.bin`, 264,464,607 bytes,
    SHA-256 `49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f`.
  Each URL is
  `https://huggingface.co/ggerganov/whisper.cpp/resolve/main/<file>`. There is
  still no arbitrary file picker and no unpinned model. For performance on a
  slow CPU the recommended order is `medium_q5_0`, then `small_q8_0` (lower
  accuracy); `large_v3_turbo_q5_0` trades short-take speed for long-form
  accuracy.
- **Explicit download or manual placement:** nothing downloads automatically.
  The Settings → Dictation (and onboarding) model card follows the selected
  model and shows its state (missing, downloading with progress from the
  `.part` file, ready/verified, or invalid) with an explicit Download action
  and retry after failure. The download writes a private `<file>.part`, checks
  the expected length and SHA-256, and only then renames it into place
  atomically; any failure removes the partial. Selecting a different model
  downloads that model separately; several pinned files may coexist. Placing the pinned file manually in
  `~/.warp/scribe/models/` also works. There is no CLI download command;
  `doctor` reports the state and never downloads. A missing, partial or
  invalid selected model makes local dictation refuse to start with a clear
  sentence naming that model.
- **Live behavior (live mode only; segmentation is fixed):** 16 kHz mono
  100 ms stream; trailing silence of 0.6 s at RMS below 0.01 (with at least
  1.0 s buffered and 0.35 s of speech) finalises a segment; the longest
  segment is 25 s; previews run every 5 s of audio over the last 8 s at beam
  1; finals use `whisper_beam` (default 5),
  temperature 0 with no temperature fallback, no previous-text conditioning
  and no audio overlap; the prompt is `keyterms` followed by the last 30
  normalized context words. Preview events only update the overlay/active
  segment and never enter the transcript; final segments are injected in
  order. A stop flushes the remaining buffer only when at least 0.5 s is
  buffered and the speech gate passed. Silence or too-short audio produces no
  output. Previews refresh periodically and final text arrives at a segment
  boundary: this is not a streaming recognizer. Audio captured while the
  in-process model is still loading at the start of a live take is kept and
  replayed to Whisper once it is ready (up to two minutes), so the opening
  words of a cold take are not lost; the cloud engine keeps its two-second
  connect pre-roll.
- **Language and keyterms:** `whisper_language = "auto"` lets Whisper detect
  the language and transcribe with it in the same pass; a fixed 2–3 letter
  code pins it. This is separate from the ElevenLabs `language`; switching
  engines leaves each engine's language untouched. `keyterms` are passed as
  Whisper prompt/hotwords using the same
  limits as the cloud path; unlike Scribe there is no keyterm surcharge.
- **Performance settings:** `whisper_threads` (auto or 1–16; 6–8 is the
  recommended starting point on a hybrid 15 W U-series laptop),
  `whisper_beam` (1–8; 1–2 recommended for speed, 5 default for accuracy),
  `whisper_adaptive_audio_ctx` (recommended for short batch takes; shrinks the
  encoder window to the audio length under 30 s) and `whisper_device`
  (`cpu` default, or `vulkan` when built with the optional `vulkan` feature).
  All apply to the next take and are refused during a take except `keyterms`.
  For faster local runs keep the laptop plugged in and use the OS performance
  power profile; the app never changes OS power settings.
- **Resources and footprint:** in-process inference on one worker thread.
  With CPU inference the default thread budget is automatic (logical CPUs,
  capped at 16); `whisper_threads` overrides it. CPU execution is the default
  and the most reliable; a build made with `cargo build --features vulkan`
  (Vulkan headers and `glslc` required) can run on the Vulkan GPU and falls
  back to CPU when the GPU context cannot be created. The default model is
  about 0.8 GB and about 1.6 GB class RAM is expected while loaded; the other
  pinned models are about 0.5 GB (`medium_q5_0`), 0.6 GB
  (`large_v3_turbo_q5_0`) and 0.3 GB (`small_q8_0`). whisper.cpp is compiled
  into both binaries, so the app is larger; no model is bundled in the
  repository or release payloads.
- **Batch paths and history:** `dictation_mode = "batch"` records the whole
  take and transcribes it once after stop with the whole-WAV final-beam path
  (no live gate or previews); the Scribe batch options do not apply to it.
  `transcribe --file` (batch, and realtime which runs the live gate over the
  WAV), `retry-last`, failed-take recovery and the `--mode realtime` file test
  use the same selected local model when the local engine is selected. History
  and status record `whisper-medium` for `medium_q8_0`, `whisper-medium-q5_0`
  for `medium_q5_0`, `whisper-large-v3-turbo` for `large_v3_turbo_q5_0` and
  `whisper-small` for `small_q8_0`, in live and batch mode.
- **Doctor and key checks:** with `engine = "whisper"`, `doctor` adds the
  stable `local_model` (presence, size and SHA-256 for the selected model;
  missing/invalid fail, downloading warns) and `local_runtime` (selected
  model, threads, beam, encoder window, device and CPU readiness) checks. A
  missing ElevenLabs key is reported as an OK info note for `key_present`.
  `--online` and `verify-key` remain cloud key checks. The onboarding API-key
  card and the Settings → Dictation Scribe-only fields are hidden for the
  local engine; Settings → General can still show the API-key/verify section,
  which the local route does not need.
- **No silent switch:** selecting `whisper` is a normal setting change; you can
  switch back to `elevenlabs` at any time. The only local use while
  `engine = "elevenlabs"` is the retry-only fallback described next.

## Retry fallback

`fallback_to_local` (default `false`) applies only while
`engine = "elevenlabs"`. When it is true and the pinned model is present and
verified, only a failed take's retry — the UI Retry action or
`warp-scribe-cli retry-last` with the spooled WAV — is sent to the local model
instead of Scribe batch. Otherwise the retry uses the current batch options
from settings (language, keyterms and the three Scribe batch options) and the
usual `scribe_v3` → `scribe_v2` batch fallback. The retry still writes the
empty finished marker, delivers at most once and records the recovered text
in history (model is the selected local model id for a local retry, or the batch model that
produced the text for a cloud retry).

- If the model is missing or invalid, retry behaves as before (cloud; with no
  key the existing missing-key sentence applies).
- If a local retry fails, the WAV stays spooled, the error is reported and no
  automatic cloud retry is attempted.
- Mid-take reconnect stays on the cloud engine and never switches engines;
  take-start cloud errors are never recovered by the local engine.
- `fallback_to_local` is not a "local mode": with `engine = "elevenlabs"` live
  dictation and normal file transcription remain cloud calls.

## Injection modes and focus safety

Warp Scribe has two dictation engines (ElevenLabs Scribe and local Whisper
Medium) and two input paths: the focus-token-checked fcitx5 addon and a
clipboard fallback. The engine choice does not change injection.

| `inject` | With a focused fcitx5 input context | Without one / when live fails |
|---|---|---|
| `auto` (default) | Live preedit and committed segments through the token. | Record; at stop insert once through the token if the same target still has a fresh token, otherwise copy the text (clipboard-only). |
| `live` | Live only. | Never paste. On missing context or addon/focus failure, copy the transcript (or the uncommitted remainder) once and report the state. |
| `deferred` | Record the whole text and insert it once at stop through the token if it is still current; otherwise copy. | Same token-checked insertion or clipboard-only copy. |
| `clipboard` | Never touch the addon or a focus token: record the take, keep live partials overlay-only, and copy the finished transcript once at stop. | Same; works even with no focused window or Warp Scribe focused. |
| `overlay` | Never touch the addon or a focus token: record the take, keep live partials overlay-only, auto-copy the finished transcript once at stop, and show it on the interactive overlay with Copy and New dictation actions. | Same; works even with no focused window or Warp Scribe focused. |

In `dictation_mode = "batch"` there is no live transcript: every `inject`
value except `clipboard`/`overlay` (`auto`, `live` or `deferred`) takes the deferred end-of-take path, the
finished transcript is inserted once at stop when the target token is still
current (otherwise copied once, clipboard-only), `clipboard`/`overlay` copy once at
stop without inserting (`overlay` also shows the result card), and `live_preedit` and `hold_live` have no effect.

`inject = "clipboard"` is the explicit clipboard-only mode: it never calls
`SendInput` or a synthetic key chord on Windows and never touches the fcitx5
addon on Linux. The take is recorded normally (overlay, tones, media pause,
history and spool semantics apply), commits accumulate in memory, and
`stop` writes the joined transcript to the clipboard once with `last_outcome =
"copied"`. History re-paste and `retry-last` also copy instead of inserting.
T06 controlled-paste remains disabled.

`inject = "overlay"` is the interactive copy-only mode: it has the same
no-typing, auto-copy and batch behaviour as `clipboard`, then keeps the result
on the overlay. The result card shows the transcript, a **Copy** button (copy
the transcript again) and a **New dictation** button. After
`overlay_collapse_secs` it collapses to a persistent 64×64 circular microphone
button with no stray shadow or border line. The
microphone is mapped immediately when overlay injection is selected (including
at app startup) and returns whenever the overlay is idle, after a
result-less/cancelled take, or when the local transcribing X cancels
finalisation. Hover does not open the card or hold it open. Clicking the idle
microphone starts dictation; clicking a collapsed result microphone expands
the result again. On Windows dragging it — including a single fast flick
released immediately outside the old window rectangle — moves the overlay to
another position on the screen (clamped to the monitor work area; Linux layer-shell drag is not
implemented). New dictation starts a new take. The
overlay surface stays pointer-interactive only for that result/microphone
state and still never requests keyboard focus. Active overlay-mode dictation is
the other interactive state: while preparing or recording, the listening card
(or compact batch pill) stays on top only to expose an X at the far right.
Clicking it cancels that take at once — Connecting/Recording closes capture,
drops pending injection without copying, deletes the private WAV and returns
directly to Idle without transcribing or writing history, so the overlay goes
back to its standby microphone. This dictation X is available for both cloud
and local engines. With the local Whisper engine, its `Transcribing…` card is
also interactive with the X; clicking it aborts that finalisation immediately
and returns to the microphone as described above. Cloud transcribing and all
non-overlay active cards keep their click-through, non-cancellable drain. If `show_popup = false`, the copy still
happens but no interactive overlay is shown. Overlay mode is the recommended
choice when the subject prefers reviewing/copying on the overlay instead of
direct typing.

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
and apply live: `engine`, `fallback_to_local`, `dictation_mode` and the batch
options choose the next take's engine, retry fallback, mode and batch request;
model/language/commit/VAD/keyterms/reconnect affect the next cloud live take;
`whisper_language` affects the next local take (live, batch or local retry);
`inject`, `live_preedit`, `hold_live`, `commit_timeout_ms`, `clipboard`
and `paste_settle_ms` affect the router; history retention affects the next
history write; `tones`, `pause_media`, `show_popup`, `reduce_motion` and
`start_at_login` take effect live through the controller/host; `shortcut`
restarts the Windows hook or regenerates the Linux snippet (the owner reloads
Hyprland). During a take only `keyterms` is accepted: live mode forwards it to
the running session; batch mode saves it, a take that has not started
finalising picks it up, and a take already finalising keeps its snapshot with
a door note saying so. Every other key is refused with a sentence and leaves
the running configuration and file unchanged. A rejected value changes
nothing.

The Settings UI (T30–T31) has General, Dictation, Injection, History, Feedback
and Diagnostics sections covering the fields above plus the shared suite text
size/palette controls, the API-key verify/store flow, the held-media-player
list with Resume media and the read-only doctor checks.
**Dictation** starts with the engine choice, followed by the **Dictation
mode** segmented control (Live/Batch). For `elevenlabs` live mode it shows the
Scribe live fields (model, commit, VAD, secondary languages, background
filter, multilingual mode, keepalive and reconnect context), the ElevenLabs
language,
keyterms, `fallback_to_local` and `max_session_secs`; in cloud batch mode it
shows language, the three Scribe batch options, keyterms, `fallback_to_local`
and `max_session_secs` and hides the live-only fields. For `whisper` it hides
the Scribe-only fields and shows the local model state with its explicit
Download/retry action; local batch adds a note that the Scribe batch options
do not apply and keeps the model card, Whisper language, keyterms and
`max_session_secs`. `fallback_to_local` is shown only for the cloud engine.
The engine-specific language row (`language` for ElevenLabs,
`whisper_language` for Whisper) and `keyterms` stay available for both modes.
The
onboarding page uses the same conditional cards, skipping its
API-key card for local: cloud Finish needs key + addon +
snippet; local Finish needs model ready + addon + snippet on Linux (model
ready + platform readiness on Windows). Skip keeps the engine selection but
never marks onboarding complete.
The History pane links to the full History view (newest-first list,
Turkish-lenient search, selectable detail with metadata, Copy, target-verified
Paste, Delete, two-step exact-count clear and usage line).
The Injection pane carries explicit T06 Option A labels: `clipboard = restore`
and `paste_settle_ms` are marked guarded-paste-only/currently inert because no
synthetic paste or restore is attempted in v0.1.
In batch mode it hides `live_preedit` and `hold_live` and explains that the
transcript is inserted once at stop (every `inject` value takes the deferred
path). With `inject = "clipboard"` or `"overlay"` it also hides
`live_preedit` and `hold_live` and explains that the finished transcript is
copied to the clipboard once at stop without typing; `overlay` additionally
shows the collapse-timeout field and the Copy/New dictation/microphone
behaviour.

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

The local Whisper engine needs no API key; the key flow below is for the
ElevenLabs cloud engine. `doctor` reports a missing key as an OK info note
while `engine = "whisper"`, and `verify-key`/`doctor --online` remain cloud
key checks. The ElevenLabs API key is resolved in this order:

1. `$ELEVENLABS_API_KEY` in the app/CLI environment;
2. `~/.warp/scribe/api-key` (`0600`, directory `0700`).

The key file is plaintext, readable by the user and anything running as that
user. A key file readable by group/other still loads with a warning naming the
file and mode; its value is never printed. The key value never appears in
settings, logs, doctor output, status output or errors. It is trimmed when
read and written with a trailing newline. The old app's key files are never
read or copied.

The Settings → General pane and first-run onboarding (T30–T32) provide the
cloud key flow: enter a new key in a masked field; **Verify & save** verifies it in
memory with the free realtime handshake (no audio upload) through the
background `PanelServices` seam and only then calls `key::store` (`0600`). A
rejected key leaves the existing key/file untouched and is never echoed;
**Verify current key** checks the existing environment/file key. An
`$ELEVENLABS_API_KEY` key is reported as present and used directly, never
copied into the key file, and the value is never displayed after entry. The
CLI `settings get`/`set` reports only key presence and does not change the
key; `warp-scribe-cli verify-key`, `doctor --online` and `config check` remain
available (the first two upload no audio; `config check` never prints the
value). With the local engine selected, the onboarding API-key card is hidden
and Finish does not require a key.

## Validation and recovery

- On load, out-of-range values are clamped or reset with warnings matching the
  old app's ranges: VAD `0.192`–`3.0`; commit timeout `100`–`5000` ms; keyterms
  100 terms/50 chars/1000 chars; secondary languages at most 10; keepalive `0`
  or `500`–`10000`; history retention days `1`–`3650` and entries
  `1`–`100000`; `max_session_secs` positive; window box floor/clamp rules. The
  warnings name the file and value but never a key.
- `engine` must be `elevenlabs` or `whisper`; `dictation_mode` must be `live`
  or `batch`; `batch_numbers_format` must be `digits` or `words`;
  `fallback_to_local`, `batch_no_verbatim` and `batch_tag_audio_events` must
  be `true` or `false`. An invalid edit is refused and changes nothing.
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
`models/` (the explicitly downloaded or manually placed pinned Whisper model,
never bundled),
`media-pause.json`, `onboarding.json`,
`cues/` (generated tone WAVs), `ipc.port`/`ipc.token`, `instance.lock`,
and `hyprland/warp-scribe.lua`; logs go to
`~/.warp/logs`. The installed fcitx5 payload lives separately at
`$XDG_DATA_HOME/warp-scribe/fcitx5` (normally `~/.local/share/warp-scribe/fcitx5`),
with its `.conf` copied to `$XDG_DATA_HOME/fcitx5/addon/`.
