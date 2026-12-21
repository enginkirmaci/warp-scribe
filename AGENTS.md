# warp-scribe — agent instructions

Read `../warp-suite/AGENTS.md` first for the suite rules (workspace, pins,
gates, build/install conventions). This file adds the Warp Scribe specifics and
the provenance rules that are easy to break.

## Licence and provenance

- Warp Scribe, its addon and its new scaffolding are **MIT**. The shared
  `warpui-kit-*` crates and `omarchy-scribe` are MIT and may be ported with
  their notices preserved. Existing GPL-3.0 app repositories are read for
  patterns only — never copy their code, assets or generated docs, and write
  this app's scripts, hooks, workflows and docs fresh.
- `omarchy-scribe` is read-only. Never modify, remove or reconfigure its files,
  its config, its addon (`/scribe`, `scribe_commit`) or its service. Keep the
  new addon, D-Bus object and data names distinct from it.
- Preserve the MIT notice in `LICENSE` and `NOTICE`; the addon carries the same
  notice and the release/suite payload carries `share/warp-scribe/LICENSE` and
  `NOTICE`. Do not copy prose from GPL app/suite docs or old Omarchy docs; only
  the MIT old app is a behavioural source (with notice preserved) and its prose
  still gets rewritten fresh.
- Third-party notices: the local Whisper engine compiles whisper.cpp and ggml
  (MIT, Copyright (c) 2023-2024 The ggml authors) through whisper-rs
  (Unlicense). Keep their attribution and the whisper.cpp MIT notice in
  `NOTICE`. The model file is not distributed in the repository or bundles
  (only a pinned URL, size and SHA-256); never commit it.
- No keys, audio, transcripts, IPC tokens or window titles in code, tests,
  logs, docs, screenshots or commits. Tests use fake keys and sample text only.

## Shape and boundaries

- One repository, no `[workspace]` table. Package `warp-scribe` builds two
  binaries from cargo's defaults: `src/main.rs` → `warp-scribe` (GPUI host) and
  `src/bin/warp-scribe-cli.rs` → `warp-scribe-cli` (console client).
  `crates/warp-scribe-core` is the headless core and must stay free of GPUI and
  application-library imports.
- The GUI owns the core, the door, the tray, the overlay and the main window.
  There is no separate daemon binary. `warp-scribe-cli` links
  `warp-scribe-core` directly; it never imports the app library and answers
  `--version` before any lock, log, window, core or door lookup. Hold commands
  (`start`/`stop`/`toggle`/`quit`/`status`) never auto-launch the app.
- The app is tray-first under `QuitMode::Explicit`. Closing the main window
  leaves the process alive when `close_to_tray` is true (default); with false it
  takes the explicit quit path. Only the explicit quit path stops capture,
  flushes state, releases media, unpublishes endpoints and lock, drops the tray
  and exits. A background/autostart launch (`--background`) opens no window; a
  second launch forwards `open` (or pings) and exits without a second core.
- The host reaches the core only through `src/core_host.rs`'s `CoreBackend`
  seam. Keep the host entity retained app-wide (`HostRetainer`), open windows
  outside `host.update` with `cx.defer`, await the window-open task, and assign
  the handle only after it resolves (revalidate stale/quit state before and
  after the await; remove a window that became stale); poll on the timer pump
  (this GPUI does not service cross-thread wakeups on foreground tasks). Never
  construct a second session/controller in the host.
- Data lives under `~/.warp/scribe` (resolved from `HOME`, not XDG) and logs
  under `~/.warp/logs`; summary in [docs/privacy.md](docs/privacy.md). History
  stores text + metadata only — never audio paths. Successful/empty takes
  (live or batch) delete their WAV; failed takes stay in the private
  `recordings/` spool for retry. `~/.warp/scribe/models/` holds the explicitly
  downloaded or manually
  placed pinned Whisper model (not audio, not history, not bundled). The retry
  path writes an **empty** `0600` `<take>.txt` metadata-only
  finished marker (no transcript text; an old text sidecar is still respected
  as a finished marker) that is kept as the idempotency marker; the recovered
  text is recorded in history when history is enabled (once, with source
  `retry-last`; usage sums stored entries). The onboarding completion
  marker is the private `onboarding.json` (`0600`); missing/corrupt/future
  means "not completed", and dismissing a step never marks it complete.
- Settings are flat snake_case JSON (`schema_version: 1`) at
  `settings.json`; unknown keys survive, newer schema is left untouched,
  malformed files are reported without crashing startup, and the API key is
  never in settings. `keep_audio`, `key_file` and `osd` do not exist here
  (`osd` → `show_popup`). The dictation-engine keys are `engine`
  (`elevenlabs` default, or `whisper`) and `fallback_to_local` (default
  `false`); `shortcut` defaults to `right-alt` on Linux and
  `ctrl+shift+space` on Windows. `dictation_mode` defaults to
  `live` (`live` or `batch`); the Scribe batch keys are `batch_no_verbatim`
  (default `true`), `batch_numbers_format` (default `digits`, or `words`) and
  `batch_tag_audio_events` (default `false`). `language` is the ElevenLabs
  language and `whisper_language` is the separate local Whisper language
  (both default `auto`; switching engines never rewrites the other value).
  `overlay_collapse_secs` defaults to `8` (range 2–120 s; `inject = "overlay"`
  collapses its result card to the microphone after this many seconds).
  `FIELDS` is 40 editable keys: the local performance keys are `whisper_model`
  (default `medium_q8_0`, or `medium_q5_0`, `large_v3_turbo_q5_0`, `small_q8_0`),
  `whisper_threads` (default `auto`, or 1–16), `whisper_beam` (default 5, range
  1–8), `whisper_adaptive_audio_ctx` (default false) and `whisper_device`
  (default `cpu`, or `vulkan` when built with the optional `vulkan` feature).
  `Settings::display_model()` returns the selected local model id
  (`whisper-medium` for the default, `whisper-medium-q5_0`,
  `whisper-large-v3-turbo` or `whisper-small`) and `scribe_v3` for cloud batch
  (the configured live `model` otherwise).

## Dictation engines (local Whisper)

- `engine` selects ElevenLabs Scribe (cloud, default) or the in-process local
  Whisper engine. `EngineProvider` dispatches live and batch work from
  `LiveOptions`/`BatchOptions`; `RealtimeConnector::for_engine` builds it.
  Both engines stay behind the shared `TranscriptionProvider`/`LiveSession`
  seam, and the core stays free of GPUI. `status`/history record the
  `display_model()` string (the selected local model id locally). Idle settings
  changes (including engine, fallback, mode, batch options and the local
  performance keys) apply to the next take;
  during a take only `keyterms` is accepted (live mode forwards it; batch mode
  saves it for the next batch request as described below).
- `dictation_mode = "batch"` records the whole take to the private WAV spool
  (capture writes chunks and keeps the overlay level/heartbeat; no live
  socket is opened) and transcribes once after stop in the background
  finalisation task: cloud Scribe batch (`scribe_v3`, then `scribe_v2` on a
  model refusal) with `language`, `keyterms` and the three batch options, or
  the local whole-WAV final-beam path. There is no live partial/preedit/live
  insertion; injection takes the deferred end-of-take path for every saved
  `inject` value except `clipboard`/`overlay` (which stay copy-only;
  `inject = live` never live-types), and the finished transcript is inserted
  once at stop through the target-guarded path.
  Successful/empty batch takes delete their WAV; failed batch takes keep it
  for `retry-last`; media pause, tones, `max_session_secs`, history and spool
  semantics are unchanged. History and status record `scribe_v3` for cloud
  batch or the selected local model id for local batch (cloud retry history
  records the transcript's actual `scribe_v3`/`scribe_v2` model). Batch options are
  Scribe-only (the local engine ignores them): `no_verbatim`,
  `numbers_format` (only Scribe v3 honours it; the v2 fallback ignores it) and
  `tag_audio_events` are sent in the multipart request, with
  `batch_no_verbatim` on, digits and no audio-event tags by default.
  `retry-last` and `transcribe --file --mode batch` use
  `BatchOptions::from_settings`; retry uses
  `BatchOptions::for_retry` so `fallback_to_local` still applies only to a
  failed take's retry.
- Local engine: in-process whisper.cpp via `whisper-rs`. CPU by default, one
  worker thread; `whisper_threads` = `auto` (logical CPUs capped at 16,
  available-parallelism fallback 4) or 1–16; `whisper_beam` = final beam 1–8
  (default 5; live previews stay beam 1); `whisper_adaptive_audio_ctx`
  (default false) shrinks the encoder window to the audio length plus a margin
  for takes under 30 s; `whisper_device` = `cpu` (default) or `vulkan` when
  built with the optional `vulkan` Cargo feature (`whisper-rs/vulkan`;
  Vulkan headers and `glslc` required at build time); the engine logs and
  falls back to CPU when the feature is absent or the GPU context cannot be
  created. The four pinned models under `~/.warp/scribe/models/` are
  `medium_q8_0` (default, `ggml-medium-q8_0.bin`, 823,369,779 bytes, SHA-256
  `42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502`),
  `medium_q5_0` (`ggml-medium-q5_0.bin`, 539,212,467 bytes, SHA-256
  `19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f`),
  `large_v3_turbo_q5_0` (`ggml-large-v3-turbo-q5_0.bin`, 574,041,195 bytes,
  SHA-256 `394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2`),
  and `small_q8_0` (`ggml-small-q8_0.bin`, 264,464,607 bytes, SHA-256
  `49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f`), each
  from `https://huggingface.co/ggerganov/whisper.cpp/resolve/main/<file>`.
  There is no arbitrary file picker or unpinned model. For performance the
  recommended order on a slow laptop is `medium_q5_0`, then `small_q8_0`
  (lower accuracy); `large_v3_turbo_q5_0` is the long-form accuracy choice.
  The vendored `whisper-rs-sys` bindings carry the Vulkan device-enumeration
  declarations behind the `vulkan` feature (see `vendor/README.md`).
- Download is explicit only: Settings → Dictation / onboarding model card
  (for the selected model), or manual placement of the pinned file. Never auto-download and never download
  from `doctor` or a CLI command. The download streams to a private
  `<file>.part`, checks declared length, byte count and SHA-256, then renames
  atomically; any failure removes the partial. A missing, invalid or partial
  model makes local dictation refuse to start with a clear sentence naming the
  selected model. No model is bundled in the repo or release payloads. Several
  pinned model files may coexist; switching `whisper_model` downloads that
  file separately and status/doctor/model card follow the selection.
- Fixed local live defaults (not settings): 16 kHz mono 100 ms stream; trailing
  silence 0.6 s at RMS < 0.01 with >= 1.0 s buffered and >= 0.35 s speech →
  final; longest segment 25 s; preview every 5 s of audio over the last 8 s at
  beam 1; finals beam = `whisper_beam` (default 5); `whisper_adaptive_audio_ctx`
  applies to preview and final requests under 30 s; temperature 0 with no
  temperature fallback; no previous-text conditioning; prompt = keyterms then
  the last 30 normalized context words; no audio overlap. Previews update only
  the overlay/active segment and never enter the transcript; finals are
  `Committed` in order.
  `stop_and_drain` flushes the remaining buffer only when >= 0.5 s and the
  speech gate passed. The session's stop-drain bound is 120 s for the local
  engine (the cloud path keeps `DRAIN_TIMEOUT + DRAIN_GRACE`), because CPU
  inference of the tail segment plus any queued preview/final normally takes
  several seconds; exceeding it still fails the take and keeps its WAV.
  Silence/short audio is discarded. `whisper_language = auto` lets
  Whisper detect and then transcribe in the same pass (whisper.cpp's
  `detect_language = true` is detect-only and returns before decoding, so the
  engine never sets it); a fixed 2-3 letter code pins it. Cloud requests use
  `language`; local requests and local retry fallbacks use
  `whisper_language`. Do not claim streaming,
  audio overlap, an automatic download or a separate local-only mode.
- Stopping ends capture promptly and finalises in the background. The phase
  stays `Finalising` (overlay `Transcribing…`) while the provider drain runs;
  the session emits its 2 s heartbeat during finalisation so the overlay
  watchdog does not hide the card on a long local final. `Start`/`Toggle`
  during `Finalising` are refused as `Busy` (the controller stays responsive,
  so a second shortcut press never queues a new take) and `Stop` is idempotent.
  Paused media is released 2 s after capture actually ends, independent of
  transcription, on normal stop, natural source end and failure paths. The
  finish steps (tail commit, injector stop, history, spool settle) run outside
  the controller select loop so an ordinary tick or shortcut command cannot
  cancel them; `Session::stop` remains the blocking wrapper used by direct
  callers and quit. The one explicit mid-finalisation cancellation is the
  local-only `CancelTranscription`: it aborts the background task, drops
  pending injector text without copying, deletes the private WAV and returns
  to Idle. A whisper.cpp inference already executing may finish on its worker
  thread, but its result is discarded and never reaches the clipboard or
  history. Cloud finalisation is never cancellable.
- The local route needs no API key and sends no dictation audio over the
  network; its only network action is the user-initiated pinned model download
  from Hugging Face. `transcribe --file` (both modes), `retry-last`,
  failed-take recovery, `dictation_mode = "batch"` and `--mode realtime` file
  tests use the same local model when selected (local realtime runs the live
  gate; local batch runs the whole-WAV final beam).
- Retry fallback: `fallback_to_local = true` is meaningful only while
  `engine = elevenlabs`. Only a failed take's retry (UI Retry / `retry-last`
  with the spooled WAV) may use the verified local model; `RetryOptions`
  carries the engine and `local_fallback` through `BatchOptions::for_retry`.
  If the model is missing/invalid, retry keeps its previous cloud behaviour.
  If a local retry fails, the WAV stays spooled and no automatic cloud retry is
  attempted. Mid-take reconnect is unchanged and never switches engines;
  take-start cloud errors are never recovered by local; there is no silent
  engine switch.
- Doctor: with `engine = whisper`, emit the stable checks `local_model`
  (presence, size and SHA-256 for the selected model; missing/invalid fail,
  downloading warns) and `local_runtime` (selected model, configured threads,
  final beam, adaptive encoder window, device and CPU readiness). A missing key is an OK info note for
  `key_present`; existing ids for the default engine stay unchanged.
  `--online` and `verify-key` remain cloud key checks (no key: online check is
  skipped, `verify-key` reports no key); `doctor` never downloads the model.
- UI: Settings → Dictation selects the engine then the **Dictation mode**
  segmented control (Live/Batch) and hides Scribe-only fields for local,
  showing the model selector, model status and explicit download, plus the
  performance controls (inference threads, final beam, adaptive encoder
  window, CPU/Vulkan device) whose descriptions name the recommended /
  better-performing choice and a power-profile tip. The model card follows
  the selected model. The model and performance rows show the same copy in
  live and batch mode, and apply to the next take. In cloud batch it
  shows the ElevenLabs language, the three batch options, keyterms,
  `fallback_to_local` and
  `max_session_secs` and hides the live-only model/commit/VAD/
  secondary_languages/filter_background_audio/multilang_mode/keepalive/
  reconnect_context fields; local batch shows the model selector, model card,
  the performance rows, the Whisper language (`whisper_language`),
  keyterms and `max_session_secs` with a note that the Scribe-only batch
  options do not apply. The Injection pane hides `live_preedit`/`hold_live` in
  batch mode and in `inject = "clipboard"`/`"overlay"` mode, and explains that
  insertion happens once at stop (clipboard mode copies once at stop and never
  types; overlay mode adds the collapse-timeout field and the interactive
  Copy/New dictation/microphone behaviour).
  Onboarding
  offers Cloud (ElevenLabs) / Local (Whisper) with conditional cards.
  Local Finish requires model ready + addon (loaded or restart-needed) +
  snippet on Linux, or model ready + platform readiness on Windows; cloud
  keeps its existing conditions. Skip never writes the completion marker but
  keeps the selected engine. Model status/download run through the
  `PanelServices` seam off the foreground thread, with fakes in headless
  probes. Status shows the active engine/model compactly.
- Footprint: whisper.cpp is compiled into both binaries, so app size grows;
  the default model is never bundled (~0.8 GB download, ~1.6 GB class RAM) and
  the selectable alternatives are ~0.5 GB (`medium_q5_0`), ~0.6 GB
  (`large_v3_turbo_q5_0`) and ~0.3 GB (`small_q8_0`). Source builds need CMake
  and a C++ toolchain; the optional `vulkan` feature additionally needs Vulkan
  headers and `glslc` (`cargo build --features vulkan`). `vendor/whisper-rs-sys`
  is a fork of whisper-rs-sys 0.15.0 whose checked-in bindings replace
  build-time bindgen, so no LLVM/libclang is needed; see `vendor/README.md`
  before changing or updating it.

## Input, addon and focus safety

- The addon is `warp_scribe_commit` / `libwarp_scribe_commit.so`, object
  `/warp_scribe`, interface `io.github.enginkirmaci.WarpScribe1`; the old
  `/scribe` / `io.github.omarchy.Scribe1` addon must keep working alongside it.
  Addon API/details: [docs/adr/0002-focus-token.md](docs/adr/0002-focus-token.md).
- The focus-token contract is the primary safety guard: `GetFocusToken` returns
  a fresh token for the focused input context; `SetPreeditFor(token, text)` and
  `CommitStringFor(token, text)` act only while that token is current, inside
  fcitx5's event loop. A stale/empty token returns false and touches no client.
  Focus-out clears Warp Scribe's own preedit; a focus move never retargets.
  The router must use the token-checked methods; legacy unguarded addon methods
  exist only for compatibility.
- **T06 Option A (owner-approved 2026-12-15): v0.1 is clipboard-only for
  no-input-context and focus-loss cases.** `PASTE_FALLBACK_ENABLED = false`;
  the guarded wlroots virtual-keyboard paste seam stays compiled but is never
  called and no synthetic key chord is sent. `clipboard = "restore"` and
  `paste_settle_ms` are inert under this route; do not claim paste or restore
  in docs. Warp Scribe's own windows (`warp-scribe*` app-id) are never injection
  targets.
- **Explicit clipboard-only injection mode (Windows
  `inject = "clipboard"`).** The router records the take, keeps live partials
  overlay-only, and copies the finished transcript once at stop
  (`last_outcome = "copied"`). It never touches the fcitx5 addon/focus token
  and never calls Windows `SendInput`, so it works even with no focused target
  or Warp Scribe focused; this is the mode for Windows machines where AV/EDR
  should not see synthetic input. It stays clipboard-only in batch mode (only
  `auto`/`live`/`deferred` map to the deferred end-of-take path there), and
  history re-paste/`retry-last` copy instead of inserting. The keyboard
  shortcut hot key still runs.
- **Interactive overlay mode (`inject = "overlay"`).** It has the same
  copy-only core route as `clipboard` (auto-copy once at stop, no addon/focus
  token/`SendInput`, copy-only history re-paste/`retry-last`, preserved in
  batch mode) and uses the finished snapshot's `last_transcript`. The host
  keeps the result on the overlay (`OverlayMode::OverlayResult`): a 480×164
  interactive card (same 520 wide window) with the transcript, Copy (re-copy
  through GPUI's clipboard) and New dictation, and a collapsed 64×64 true-circle
  microphone button (96×96 window with a 16 px transparent surround; no drop
  shadow on this tiny surface, where its blur would clip). GPUI's transparent
  Windows client paints a stray dark top row across its 80×72 content area
  above content that sits below it (also a hazard from Windows 11's restored
  DWM popup outline). `overlay_windows` clears `DWMWA_BORDER_COLOR`
  (`DWMWA_COLOR_NONE`) through `dwmapi` after the native placement/show pass,
  and while the overlay is mic-only installs a native circular window region
  (`SetWindowRgn`/`CreateEllipticRgn`, 42 logical-px radius centred in the
  96×96 window) that clips that top row and the transparent surround. Any
  non-mic layout clears the region with `SetWindowRgn(hwnd, None)` so the full
  result/listening card and its buttons remain visible and clickable. Pixel
  tests over a solid topmost backdrop must verify no stray pixels outside the
  64×64 silhouette.
  Overlay mode is never completely
  invisible while idle: `OverlayMode::IdleMic` maps that microphone immediately
  when the first/updated settings select `inject = "overlay"` (including at app
  startup) and again whenever a take ends without a result card, is cancelled,
  or the local transcribing X aborts finalisation; leaving overlay mode hides
  it, and `show_popup = false` suppresses mapping while keeping the state.
  After `overlay_collapse_secs` a finished card collapses to the microphone
  regardless of hover. Hover never expands or postpones the collapse. A still
  click on the idle microphone sends `CoreCommand::Toggle` to start dictation;
  a still click on a collapsed result microphone expands the result card again
  and resets the collapse deadline (no core command). Dragging the microphone
  past the 4 px threshold moves the collapsed/idle microphone window on Windows;
  window-wide pointer listeners registered from a zero-size canvas during paint
  (not a hover-gated root listener) follow one fast fling that immediately
  leaves the old window rectangle and releases, without treating it as a click.
  The dragged window moves to the drop point, clamped to the monitor work
  area, and keeps that
  bottom-centre anchor across collapse/expand and later overlays in the
  process. Linux layer-shell drag is not implemented. Only New dictation (or
  the idle microphone) sends `CoreCommand::Toggle`; a pending guard prevents a
  double click from starting then stopping the new take. Error/no-speech states
  in overlay mode also stay interactive/collapsible (Copy disabled). Finished
  states are pointer-interactive. Active cards are click-through except for
  two cancel-X states: (1) overlay-mode dictation while preparing/listening
  (Connecting/Recording), for both cloud and local engines, is interactive on
  the standard card with an X at the far right (batch pill widens from 152 to
  184 logical px for it); clicking X sends `CoreCommand::CancelDictation`, and
  the controller accepts it only while Connecting/Recording, closes capture,
  drops pending injection without copying, deletes the private WAV and returns
  directly to Idle without draining/transcribing/writing history or playing a
  failure; (2) with local Whisper the `Transcribing…` card is interactive with
  an X; clicking X sends `CoreCommand::CancelTranscription`, accepted only for
  `engine = whisper` while `Finalising`, which aborts the background
  finalisation, discards pending text without copying, deletes the private WAV
  and returns to Idle without history. Non-overlay dictation and cloud
  finalisation stay click-through and non-cancellable. Both X clicks use the
  same `overlay_cancel_pending` guard, and the Idle transition restores the
  persistent microphone. The host resizes the
  layer-shell surface / Windows tool window, sets the Linux input region to
  the card only, and on Windows clears `WS_EX_TRANSPARENT` while keeping
  `WS_EX_NOACTIVATE`/tool window/topmost/layered/DirectComposition; the
  overlay still never requests keyboard focus. Leaving overlay mode dismisses
  the persistent result; `show_popup = false` still auto-copies but hides the
  interactive surface, and `overlay_collapse_secs` changes reset the
  deadline.
- Addon installation is user-local: payload in
  `$XDG_DATA_HOME/warp-scribe/fcitx5`, `.conf` in
  `$XDG_DATA_HOME/fcitx5/addon`, and a user systemd drop-in for the **discovered**
  fcitx5 unit adding the payload and `/usr/lib/fcitx5` to `FCITX_ADDON_DIRS`.
  Never hard-code the Omarchy unit name; discover it from the running fcitx5
  process/unit. The app runs `systemctl --user daemon-reload` after changing the
  drop-in and **never restarts fcitx5**; the owner restarts it. If the
  user-local route is unavailable, print the manual `FCITX_ADDON_DIRS` step and
  the documented administrator fallback; never silently write system
  directories (`/usr/lib/fcitx5`, `/usr/share/fcitx5/addon`). Payload lookup
  order: `WARP_SCRIBE_ADDON_DIR` (authoritative if set), then
  `$XDG_DATA_HOME/warp-scribe/fcitx5`, then `<exe-dir>/../share/warp-scribe/fcitx5`.
- **No Hyprland IPC, `hyprctl`, `o.bind`/`o.bind_hold` or Omarchy helper in app
  code.** The dictation shortcut snippet is standalone native Hyprland Lua,
  generated for the selected `shortcut` (default Right Alt) under
  `~/.warp/scribe/hyprland/warp-scribe.lua` with the installed CLI path
  (seed: [examples/hyprland/warp-scribe.lua](examples/hyprland/README.md)).
  The app never edits `~/.config/hypr/*` and never reloads Hyprland; the owner
  adds the one load line at the end of `hyprland.lua`. The snippet unbinds the
  stock `ALT + Alt_R` pair and handles US/AltGr/mixed leading layouts and a
  reload mid-hold when Right Alt is selected; any other shortcut is a
  consuming hold bind. `Alt + Space` is not installed by default; the CLI
  `toggle` is for a user-chosen binding. No app code may use Hyprland IPC for target tracking;
  the guarded wlroots protocols (if used) and fcitx5 focus token are the only
  input mechanisms, and the overlay must never take keyboard focus.
- **Selectable dictation shortcut.** One normalized `shortcut` setting
  (`right-alt`, a bare f1–f24/navigation key, or modifiers
  `ctrl`/`alt`/`shift`/`super` plus one key) is edited in Settings → General →
  "Dictation shortcut" with a press-and-record control (Esc cancels) and
  "Reset to …"; a bare printable key, unknown key or modifier-only shortcut
  other than Right Alt is refused, and the core validates the same document
  before writing. **Windows uses only `RegisterHotKey`** on a dedicated thread
  (`MOD_NOREPEAT`; one press toggles dictation on/off; no low-level keyboard
  hook, no hold-to-talk, no AltGr or key consumption by the app). Windows
  cannot register a stand-alone Right Alt or Windows-key combinations, so its
  default is `ctrl+shift+space`, `right-alt` is refused there, and a
  registration failure is shown in the Settings row; the host owns the
  registration, starts it only for the shipped GUI, and restarts it when the
  idle setting changes (headless probes never register a real hot key). Linux
  keeps `right-alt` as its default and its layout-aware, non-consuming
  snippet; other Linux values are consuming hold binds and changing the
  setting regenerates the app's snippet with the selected Hyprland key string
  (the owner reloads Hyprland). A combination already grabbed by Hyprland
  cannot be captured in the app.
- Overlay details: layer-shell `KeyboardInteractivity::None`, `focus: false`,
  transparent, bottom-centre, input region cleared, no `cx.activate`; a missing
  layer-shell capability means no overlay (never a focusable fallback), and
  pointer pass-through/multi-monitor remain owner-assisted checks where
  recorded. Open the overlay with raw `cx.open_window`, **not**
  `gpui_kit::open_window`: the kit opener wraps the view in `base::Root`, whose
  component `WindowState` paints an opaque window background and border that
  show as a rectangular plate around the rounded card on a layer surface. The
  raw open is awaited; the same host update then revalidates the request and
  applies the native setup (Linux: clear the layer input region; Windows: the
  window is created hidden with `show: false` and `overlay_windows` styles,
  positions and only then shows it non-activating, so no unstyled flash). Tray
  (ksni) runs on its own thread; GPUI never touches D-Bus. The overlay carries
  no brand or engine text: while listening it is the Listening heading, the
  13-band animation and the live partial only. Listening layout: keep the
  520×124 window / 480×92 card footprint (shared by both platforms); the live
  partial is the main read, using `font_list_title()` with a 1.2 line height
  and a 2-line clamp, and
  the 13 bands sit in the heading row so two lines still fit. On Windows the
  same view uses `WindowBackgroundAppearance::Transparent` and the same inset
  480×92 rounded card and shadow through GPUI's DirectComposition path; the
  native click-through/topmost/no-activate styles stay, and the opaque Windows
  square card is gone. On Linux the card/HUD background is drawn at 85%
  opacity (`OVERLAY_CARD_BG_OPACITY`) so the desktop shows faintly through;
  Windows keeps the opaque popup colour. The microphone glyph uses
  `theme::icon_small()` and the
  13-band meter is 4 px wide on an 18 px row. In batch mode
  (`dictation_mode = "batch"`) there is no live partial and no text at all: the
  card is a compact bottom-anchored pill (`OVERLAY_BATCH_CARD_WIDTH` ×
  `OVERLAY_BATCH_CARD_HEIGHT`) containing only the microphone glyph and the
  13-band meter, with no heading, detail or error sentence; the bands animate
  while listening and the glyph colour still follows the state.
  `OVERLAY_CARD_BOTTOM_INSET` keeps the live and batch cards' bottom edges
  aligned.
  The 5-second
  overlay watchdog (`host::OVERLAY_WATCHDOG`) hides an active card after five
  seconds without a fresh core report (phase/status change, partial, level,
  outcome or session heartbeat) while keeping the phase; a fresh report
  restores it. Recording sessions heartbeat every two seconds, so a quiet take
  stays visible; keep that heartbeat wired to `CoreUpdate::Heartbeat`.
  While `Transcribing…` (Finalising), the listening meter is not drawn: a
  separate indeterminate animation shows five pulsing dots in the fixed
  `palette::PURPLE_BRIGHT`, with the heading and glyph in the same colour;
  batch mode's compact meter and glyph use the same purple wave. The host
  drives the animation from a monotonic clock (not audio levels); with
  `reduce_motion` it freezes on a static non-zero frame. Do not reuse the
  listening accent for the transcribing animation.
- Titlebar controls: on Hyprland the kit hides minimize, and Warp Scribe also
  hides zoom/maximize on Hyprland/Wayland (skipping the kit's
  `zoom_control_in_render`, whose floating probe spawns `hyprctl`); only Close is
  drawn there. Never call `Host::close_main` synchronously inside a window
  event listener (the nested window update fails and the window stays open).
  The titlebar X and compositor/WM closes through `window.on_window_should_close`
  both queue `HostEvent::CloseMain`; the pump applies `close_to_tray`: keep the
  process/tray alive when true, take the explicit quit path when false.
- v0.1 release surface (0.1.42; T01–T38 code baseline 0.1.36 `006cb29`, with
  0.1.39–0.1.42 carrying the titlebar, overlay live-text and watchdog fixes):
  the T22 shell/rail,
  About screen (`Copy version`, MIT identity/licence dialog, installed-sibling
  scan), T25 History view (newest-first list, Turkish-lenient search,
  selectable detail with metadata, Copy, Paste, Delete, two-step exact-count
  clear, usage line, empty states, keyboard list navigation), T30–T31
  Settings panes (General, Dictation, Injection, History, Feedback,
  Diagnostics) and T32 onboarding page (fresh HOME with no `onboarding.json`
  opens it; cloud Finish requires key + addon loaded/restart-needed + generated
  snippet; local Finish conditions are in the dictation-engine section above;
  either writes the marker; Skip never writes it and leaves the Continue
  setup route; it never blocks tray/quit and can be reopened from Settings →
  General → Open setup) are implemented. T39 acceptance and the T40 app
  release/suite pin are recorded; no old-app import/migration ships.
- **Settings/onboarding side effects go through `src/panel.rs`'s
  `PanelServices` seam** off the GPUI foreground thread (background executor +
  timer poll): key verification via the free realtime handshake (no audio),
  offline doctor checks, read-only addon status/install, the installed CLI
  path, and local model status/explicit download. Production wires
  `ProductionServices` in `main`; headless probes
  inject fakes. A candidate key is verified in memory and only then stored with
  `key::store` (`0600`); the key value never crosses the seam in a report or
  panel state, and `ELEVENLABS_API_KEY` is used directly without being copied.
  The T30–T31 Injection pane explicitly labels `clipboard = restore` and
  `paste_settle_ms` as T06 guarded-paste-only/currently inert; keep those
  honest labels and never suggest a paste/restore path exists in v0.1.
- **Tones and notifications are controller/session-owned.** The session owns
  the cue timing (`TonePlayer`): the start cue plays as listening begins (after
  capture opens, before the provider connects), the stop cue on entering
  Finalising before the drain, and the error cue on failure; `tones=false`
  silences and a missing/failed `pw-play` is non-fatal. Failure notifications
  use the fixed `Dictation failed` headline with a Retry action when the
  notifier supports actions (plain bounded fallback otherwise). Router
  lost-live/focus-loss/copy/insertion-failed notices go through
  `notify::InjectionNotifier` as generic desktop notifications with the fixed
  `Dictation notice` headline and no Retry action. No notification body may
  contain a transcript, key, track title or window title.
- **History re-paste** (`Session::paste_history` / `Router::paste_history`) is
  separate from a dictation: it only runs idle, verifies the active external
  target twice and uses the fcitx focus token for one commit; any
  refusal/focus loss/own-window/missing-context falls back to one clipboard
  copy with a safe reason. It never retries the commit, never sends a synthetic
  key chord, and never pastes into a Warp Scribe window. The door response
  carries `paste_outcome` (`committed`/`copied`) and a safe `note`. The landed
  History view's Paste action hides the main window without taking the
  close-to-tray/quit path, waits a settle delay (`PASTE_HIDE_SETTLE`) so the
  previous external app regains focus, then calls the same target-verified
  core path once off the UI thread; a committed insert leaves the window
  hidden with the external target focused, while a clipboard-copy fallback or
  error reopens History with the safe notice/error. Paste is disabled and
  never hides the window while a take is active; the view never pastes twice.
- `src/assets.rs` is the app-local asset source (`EmbedAssets`): embedded app
  assets first, `gpui-kit::assets::AllAssets` as the fallback for family/window
  icons; the CLI must stay free of GPUI, so do not reintroduce the
  `warpui-kit-platform` `assets` feature or pull GPUI into the console binary.

## CLI, door and doctor

- The core door is a token-authenticated loopback listener on
  `127.0.0.1:<random>`; `ipc.token` (`0600`) is published before `ipc.port`
  (`0600`) under `~/.warp/scribe`, a 32-byte random token is fresh per run, and
  both are removed on graceful quit. Requests/responses are one JSON line with
  explicit protocol version/app identity; wrong token/version/command is
  refused without taking the server down. `ping`/`status` answer from the cached
  snapshot; state-changing commands serialize through the controller.
- Current CLI commands: lifecycle `start`, `stop`, `toggle`, `status [--json]`,
  `quit`; `addon status|install|uninstall`; `doctor [--json] [--online]`;
  `verify-key`; standalone `config path|check`, `history [--json] [--limit N]`,
  `history search <text>`, `usage [--json]`, `copy-last [--id <entry>]`,
  `media [status] [--json]|resume`, `transcribe --file <wav> [--mode
  batch|realtime] [--json] [--events] [--pace realtime|none]`; and app-required
  T34 `settings [--json] | settings get | settings set <key> <value>`,
  `retry-last`, `history clear [--yes]` and `paste-last [--id <entry>]` (all
  landed in 0.1.27). `history clear` without `--yes` only reports the exact
  count (exit 0); `--yes` clears through the app and prints `history cleared`
  (typos/extra args exit 2, missing app exits 1). `paste-last` is
  target/token-verified: one focus-token commit (`Pasted N characters.`) or
  one clipboard-copy fallback (`Copied to clipboard instead: <reason>.`),
  never both, never synthetic keys, never the transcript printed; busy take,
  unknown/empty entry and missing app fail with exit 1. The History view/re-paste
  UI landed in 0.1.34. See [docs/cli.md](docs/cli.md) and
  [docs/parity.md](docs/parity.md). Exit codes: 0 success, 1 failure, 2 usage.
  Never add auto-launch to hold/state commands; standalone commands never
  require or launch the app.
- `doctor` is read-only: no file edits, no service changes, no app launch, no
  microphone; stable check ids, `{id, level, message, hint}` JSON, any `fail`
  exits 1, warnings do not. `--online` and `verify-key` use the Scribe realtime
  `session_started` handshake with **no audio upload**; never print the key,
  even if a server echoes it (the report is scrubbed). The old silence-upload
  or audio-cost claim must not reappear.
- `doctor` with `engine = whisper` adds `local_model` and `local_runtime` and
  reports a missing key as an OK info note; it still never downloads the
  model. `--online`/`verify-key` remain cloud key checks. There is no CLI
  model-download command; the Settings/onboarding model card performs the
  explicit download and manual placement in `~/.warp/scribe/models/` is
  supported. `transcribe` uses the selected engine and the local path needs no
  key; `retry-last` is app-required and follows the app's engine and
  retry-fallback logic (retry fallback is only for a failed take's retry,
  never mid-take reconnect). `transcribe --file --mode batch` and `retry-last`
  use the batch options from settings; retry adds `fallback_to_local` only for
  failed-take retries.
- Settings edits validate the whole document before writing; idle changes
  apply live without restart; during a take only `keyterms` is accepted (live
  mode forwards it to the running session; batch mode saves it, a take not
  yet finalising picks it up, and a take already finalising keeps its snapshot
  with a door note saying so), and every other key is refused without
  touching the running config or file. The CLI `settings` text output prints
  `dictation_mode`, the three batch keys, `whisper_language`, the five
  `whisper_*` performance/model keys, `overlay_collapse_secs` and `shortcut`;
  its help lists the 40 keys. The key is `ELEVENLABS_API_KEY` then
  `~/.warp/scribe/api-key` (`0600`, `Debug` redacted). Never log or print a
  key/transcript; `status` intentionally exposes `last_transcript`, and logs
  carry state/error sentences only.
- The local engine needs no API key, and its only network use is the explicit
  model download from Hugging Face. A missing key remains the cloud path's
  normal sentence; do not make local dictation or a local retry fail for a
  missing key, and do not silently fall back from cloud to local outside the
  documented retry rule.
- There is **no old-app import or migration**. The T11 importer and the
  onboarding/diagnostics import-report surfaces were removed by owner direction
  on 2026-12-16; the core, UI and CLI must not read `~/.config/omarchy-scribe`,
  its key files, its history or its language file. Warp Scribe starts with its
  own settings, key and history only.

## Suite packaging and release

- `app.toml` is lead-owned build metadata: `package = "warp-scribe"`,
  `display_name = "Warp Scribe"`, `gui_bin = "warp-scribe"`,
  `icon_prefix = "warpscribe"`,
  `scalable_svg = "packaging/linux/icons/warpscribe.svg"`,
  `linux_extra_build = "scripts/build-addon"`,
  `cargo_patch = { whisper-rs-sys = "vendor/whisper-rs-sys" }`, and
  `windows_extra = ["packaging/windows/warp-scribe.ico",
  "packaging/windows/README.txt"]`. It is Windows-capable and does not set
  `windows_skip` (the engine stages both exes). Do not edit `app.toml`,
  `Cargo.toml`, `Cargo.lock`, kit pins or `suite.toml` without ownership;
  report requested key changes to the lead.
- On Linux the `warp-installer` engine stages every bin target of the package, the
  app's `share/` payload and the hook output, and uses `gui_bin` in the desktop
  entry's `Exec=`; `share/<path>` installs to `~/.local/share/<path>`. The hook
  `scripts/build-addon <bundle-root>` stages
  `share/warp-scribe/fcitx5/{libwarp_scribe_commit.so,warp_scribe_commit.conf}`
  plus `share/warp-scribe/{LICENSE,NOTICE}`, and the tarball also carries
  top-level `LICENSE`/`NOTICE`; it is called by both the app release and the
  suite build through the engine (never a divergent second addon build). The
  hook needs CMake and fcitx5 5.1.x headers; a missing/failing hook fails the
  build with its diagnostic, and nothing in the build installs system-wide. On
  Windows the engine stages both exes, `LICENSE`, `NOTICE` and the declared
  `windows_extra` (icon and portable README). Do not add a settings seed: the
  app owns `%USERPROFILE%\.warp\scribe` and writes its defaults on first run.
- Release packaging is a thin caller of the reusable workflow:
  `.github/workflows/release.yml` uses
  `enginkirmaci/warp-suite/.github/workflows/app-release.yml@main` with
  `app: warp-scribe`, `core_crate: warp-scribe-core`, `gate: true`,
  `linux_runs_on: ubuntu-24.04`, the fcitx5 apt packages and
  no libclang setup (the vendored bindings need none), the artifact
  names, the `dry_run` input and the release body. The reusable workflow
  validates the tag against `version.toml`, runs the Rust gate on both
  platforms, checks out `warp-installer` at `target/warp-installer-helper` and runs
  `warp-installer build --standalone --root <app checkout>`; the engine builds both
  bins with `--locked`, stamps the `WARP_SUITE_*` facts, packages the Linux
  tarball through the addon hook and packages the Windows portable ZIP (both
  exes, `LICENSE`, `NOTICE`, icon and README). The reusable workflow writes
  one `SHA256SUMS`
  over the attached files and publishes. Scribe keeps the safe
  `workflow_dispatch` input `dry_run` (default `true`): a dry-run dispatch runs
  both platform gates/builds, uploads each platform's artifacts plus the
  combined `SHA256SUMS` without creating a release; publishing requires a tag
  push or `dry_run=false` on a `v<version>` tag ref. The v0.1.42 tag was
  published under the owner's T39/T40 approval and has no Windows asset. A later
  public tag/release/pin, including the first Windows-capable one, still needs
  explicit owner approval (T45); a local dry run plus checksum verification is
  the safe local check.
- Local packaging: from a warp-suite checkout with `warp-installer` built,
  `warp-installer build --standalone --root ../warp-scribe` writes flat release
  assets for the host platform under the app's `dist/` (the Linux tarball or
  Windows ZIP); `--allow-dirty` relaxes the clean-checkout guard.
  `warp-installer build --app warp-scribe` is the suite-local
  build. The reusable workflow runs the same standalone command; tag/version
  validation stays in the workflow.
- `.github/workflows/ci.yml` calls the reusable
  `enginkirmaci/warp-suite/.github/workflows/app-ci.yml@main` for the shared
  Linux/Windows Rust gate (version consistency, fmt, clippy, app and
  `warp-scribe-core` tests, locked build of both bins; `core_crate:
  warp-scribe-core`, `linux_extra_packages: cmake`,
  `build_bins: true`, `windows: true`) and keeps the Linux-only fcitx5
  addon job inline (fcitx5 5.1.x headers, CMake build and CTest).
- Packaging assets: `packaging/linux/warp-scribe.desktop` keeps
  `Exec=__WARP_SUITE_BIN__/warp-scribe`, `Icon=warpscribe`,
  `StartupWMClass=warp-scribe`; icons are `packaging/linux/icons/warpscribe-*.png`
  and the scalable SVG. `packaging/windows/warp-scribe.ico` is referenced by
  `build.rs` and copied into the portable ZIP via `windows_extra`, which also
  carries `packaging/windows/README.txt`, the portable ZIP's usage and
  unsigned-build note. The Windows slice is implemented in this repository
  (native Windows backends, `warp-scribe.exe` GUI and `warp-scribe-cli.exe`
  console), with no published Windows release yet; T45 gates the first Windows
  tag. The icon/UX assets are T08's Studio Mic; never reuse the old app's icon.
- Suites are assembled by `warp-installer suite assemble`; the combined installer is
  `warp-installer`-driven and a standalone app release ships no `warp-installer` or registration
  script. Linux
  bundles ship `bundle-install.sh`, a shim that calls
  `bin/warp-installer install --bundle .`; `bundle-install.sh --uninstall` calls
  `uninstall --bundle`. Windows bundles ship `install.cmd`/`uninstall.cmd`,
  shims that call `warp-installer.exe install --bundle`/`uninstall --bundle`. The
  `warp-installer` installs every bin, desktop entry, icon and `share/warp-scribe/`
  payload under `~/.local` (Windows:
  `%LOCALAPPDATA%\Programs\warp-suite`), registers the apps and records the
  installed files and registry entries in `~/.warp/bundle-install.json`;
  `uninstall --bundle` removes exactly those recorded files and matching
  registry entries, leaving other `~/.warp` data and unrecorded user files
  alone. No root or system fcitx5 writes. The team channel is published with
  `warp-installer channel publish <channel>` and consumed on team machines with
  `warp-installer update --channel <channel>`; the channel repository URL is local
  configuration (`~/.warp/channels.json`).

## Tests and tools

Tests never call the live API, the microphone, the user's fcitx5/DBus session,
the compositor, real media players or the notification server. Use fake
executables on `PATH`, local WebSocket/HTTP servers, a peer-to-peer D-Bus fake,
a fake MPRIS/notification backend, scratch `HOME`/XDG roots and headless GPUI
probes. Local-engine tests never download the real ~0.8 GB Whisper model from
Hugging Face and never load it: inject a test `ModelPin` and a local HTTP
server for download tests, and a scripted `LocalEngine` through
`WhisperProvider::with_pin_and_loader` for live/batch tests; use small
scratch files and `HOME` roots. Real-model download/inference and the manual
live acceptance checks are explicit owner-assisted steps, not automated
tests, recorded with their task. The only opt-in live smoke test is
`provider_live_smoke` (`#[ignore]`, requires `WARP_SCRIBE_LIVE_SMOKE=1` and a
real key, uploads no audio).

Useful checks from the app root:

```sh
cargo build --locked --bins
# optional local GPU backend (Vulkan headers + glslc required at build time):
# cargo build --locked --bins --features vulkan
cargo test --locked
cargo test --locked -p warp-scribe-core
cargo fmt --all --check
cargo fmt --all --manifest-path crates/warp-scribe-core/Cargo.toml --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets -p warp-scribe-core -- -D warnings
python3 scripts/version.py check

cmake -S addon -B .build/addon -DCMAKE_BUILD_TYPE=Release
cmake --build .build/addon
ctest --test-dir .build/addon --output-on-failure
lua examples/hyprland/test_warp_scribe.lua
# local release packaging from a warp-suite checkout with `warp-installer` built:
#   warp-installer build --standalone --root ../warp-scribe
#   (--allow-dirty allows a dirty checkout); the engine writes flat assets under
#   ../warp-scribe/dist/
```

Suite-side checks (when working in `../warp-suite`): `warp-installer build --app
warp-scribe` (suite-local build) and `warp-installer build --standalone --root
../warp-scribe` (release packaging; `--allow-dirty`),
`python3 scripts/meta/check-manifests.py`, `check-icons.py`, `check-docs.py`
(the full check-docs can hit a pre-existing linked-app issue in warp-notes),
and `warp-installer`'s tests (`cargo test -p warp-installer`). The suite build requires
CMake + fcitx5 5.1 headers for the hook; a clean kit-only/CI build does not run
the hook, and a requested bundle never silently omits it.

Never hand-edit version numbers, generated assets or build output; the
pre-commit hook bumps the version and syncs the manifests/lock. Do not commit
keys, audio, transcripts, tokens, generated `dist/`, `.build/`, `target/` or
`__pycache__/`. Do not tick `tasks/todo.md` cards or edit the lead-owned pin
table from this app repository.

## Documentation map

- Product/developer entry: [README.md](README.md).
- Settings, CLI, privacy, troubleshooting and status/coverage:
  [docs/configuration.md](docs/configuration.md),
  [docs/cli.md](docs/cli.md), [docs/privacy.md](docs/privacy.md),
  [docs/troubleshooting.md](docs/troubleshooting.md),
  [docs/parity.md](docs/parity.md).
- Gate decisions: [docs/adr/](docs/adr/0001-fcitx5-addon-load.md) (0001 addon
  load, 0002 focus token, 0003 Right Alt binding, 0004 paste/focus Option A,
  0005 GPUI surfaces/lifecycle, 0006 brand).
- Addon and snippet: [addon/README.md](addon/README.md),
  [examples/hyprland/README.md](examples/hyprland/README.md).
