# Warp Scribe

Live or record-then-batch dictation at the cursor for Linux and Windows, with a
selectable engine: ElevenLabs Scribe (cloud) or a local Whisper model.

Warp Scribe is a tray-first desktop app: hold or toggle dictation, speak, and
watch words land at the cursor in the focused app while an overlay shows the
live transcript. In batch mode the whole take is recorded and the finished
transcript is inserted once after stop. The default ElevenLabs route sends
audio to Scribe; the local route runs a pinned Whisper model inside Warp Scribe,
needs no API key and never sends dictation audio over the network. It is the
Linux-first member of the MIT side of the warp suite.

**Status:** v0.1 Linux is released as [**0.1.42**](https://github.com/enginkirmaci/warp-scribe/releases/tag/v0.1.42) (`v0.1.42`), with the T39
parity audit and owner acceptance recorded and the T40 app release and suite
pin in place. It includes the History view (newest-first list,
Turkish-lenient search, selectable detail with metadata, Copy, target-verified
Paste, Delete, two-step clear with exact count and usage), the T30–T32
Settings panes, key verify/store flow, doctor display, Feedback
held-player/Resume, explicit T06 inert clipboard labels, first-run onboarding
with its `onboarding.json` marker, generated dictation shortcut snippet and production
`PanelServices`. The T01–T38 code baseline remains 0.1.36 (commit `006cb29`);
0.1.39–0.1.42 carry the titlebar/close-to-tray, overlay live-text and
overlay-watchdog fixes. The old-app importer was removed by owner direction on
2026-12-16; no import/migration feature ships. The Windows slice (T41–T45) is
implemented in this repository behind the same headless core, with a
`windows-latest` CI gate and Windows release packaging. The owner accepted the
Windows slice and its D1–D9 decisions on 2026-12-17; the implementation is
committed as app **0.1.44** (suite version 0.2.198) with verified local
portable ZIP artifacts (the earlier per-app setup exe was retired). It is **not publicly released
yet**: the Linux v0.1.42 release and earlier have no Windows asset, and the
first Windows tag/GitHub release and suite pin remain an explicit publishing
step. See
[Status and coverage](docs/parity.md) and
[ADR 0007](docs/adr/0007-windows-platform.md) for exactly what is verified and
the documented deliberate differences.

The local Whisper Medium engine (`engine = "whisper"`) and the selectable
Live/Batch dictation mode (`dictation_mode` with the Scribe batch options) are
implemented in this checkout: the shared core, settings, CLI, doctor, panel
model/download seam and the Settings → Dictation / onboarding engine and model
cards are in place. They are **not** part of the published Linux
v0.1.42 or Windows 0.1.44 artifacts, and no release or suite pin has been made
for them yet. See [Status and coverage](docs/parity.md) for the current state.

**Docs:** [Configuration](docs/configuration.md) ·
[CLI reference](docs/cli.md) · [Privacy](docs/privacy.md) ·
[Troubleshooting](docs/troubleshooting.md) · [Status & coverage](docs/parity.md) ·
[Addon](addon/README.md) · [Hyprland snippet](examples/hyprland/README.md) ·
[ADRs](docs/adr/0001-fcitx5-addon-load.md) · [AGENTS](AGENTS.md)

## What it does

- **Selectable dictation engine.** `engine = "elevenlabs"` (default) keeps the
  cloud Scribe paths; `engine = "whisper"` runs a pinned Whisper model
  in-process on the CPU by default (or on the GPU in an optional Vulkan build).
  The local route needs no API key and sends no dictation audio over the
  network. It uses an explicit, user-requested download of a pinned model
  (Medium q8_0 by default, about 0.8 GB; Medium q5_0, Large v3 Turbo q5_0 and
  Small q8_0 are selectable in Settings) or manual placement under
  `~/.warp/scribe/models/`, about 1.6 GB class RAM for the default model while
  loaded, and exposes performance settings (threads, beam, adaptive encoder
  window, CPU/Vulkan device); whisper.cpp is compiled into both binaries, but
  no model is bundled. See
  [Local Whisper Medium engine](#local-whisper-medium-engine).
- **Selectable dictation mode.** `dictation_mode = "live"` (default) streams
  audio while you speak. `dictation_mode = "batch"` records the whole take to
  the private WAV spool and transcribes it once after stop: cloud Scribe batch
  (`scribe_v3`, then `scribe_v2` on a model refusal) with the ElevenLabs
  `language`,
  `keyterms` and the three batch options (`batch_no_verbatim` on by default,
  `batch_numbers_format` `"digits"` by default, `batch_tag_audio_events` off
  by default), or the local whole-WAV final-beam path. Batch has no live
  partial, preedit or live insertion: the finished transcript is delivered
  once at stop through the target-guarded deferred path (`inject = "live"`
  never live-types), a failed batch take keeps its WAV for `retry-last`, and
  history/status of a batch take record `scribe_v3` for cloud batch or the
  selected local model id for local batch (a cloud retry records the batch model that
  actually produced its transcript). The Scribe batch options are ignored by
  the local engine. See [Dictation modes](docs/configuration.md#dictation-modes).
- **Dictation insertion through a focus-token fcitx5 addon.** Warp Scribe
  speaks to its own addon over the session bus; every preedit and commit is
  checked against a focus token captured when the take starts, so a focus move
  never retargets text into another window. Batch mode inserts the finished
  transcript once at stop through the same target-guarded deferred path.
- **Tray-first lifecycle.** The app keeps running in the StatusNotifier tray
  when the main window closes (`close_to_tray = true`), starts at login by
  default (`start_at_login = true`, with `--background`), forwards a second
  launch to the existing instance, and quits only through the explicit quit
  path. There is no background daemon binary: the GUI owns the core, and
  `warp-scribe-cli` is its console client.
- **A suite main window.** The family titlebar and rail has History (default:
  newest-first list with Turkish-lenient search, full selectable transcript
  and metadata detail, Copy, Paste, Delete, two-step exact-count clear and
  usage), About, and Settings with six sections — General, Dictation,
  Injection, History, Feedback and Diagnostics. General includes start at
  login, close to tray, show popup, reduce motion, the shared suite text
  size/palette controls, API-key presence and the verify-current /
  verify-and-save key flow; Dictation and Injection expose the full recognizer
  and insertion settings with inline validation (including explicit T06 inert
  labels for `clipboard = restore` and `paste_settle_ms`); History links to the
  full History view and its clear action; Feedback lists held media players (identity and
  mode only) with Resume media; Diagnostics refreshes the read-only doctor
  checks. About shows Warp Scribe's MIT identity,
  version/commit/channel facts, installed sibling apps, `Copy version` and the
  full MIT licence dialog.
  Dictation selects the engine and the Live/Batch dictation mode: for
  `elevenlabs` live it shows the Scribe live fields; cloud batch shows
  language, the three batch options, keyterms, fallback to local and max
  session and hides the live-only fields; `whisper` hides Scribe-only fields,
  shows the local model status with an explicit **Download** action, and uses
  the separate `whisper_language`, keyterms and max session (with a note that the Scribe batch
  options do not apply in batch mode). The onboarding page offers the same
  engine choice.
- **Guided first-run onboarding.** A fresh HOME opens a page in the main
  window (not a blocking modal): engine choice (Cloud ElevenLabs or Local
  Whisper Medium) with a privacy/cost disclosure matching the selection, API
  key entry for the cloud engine with in-memory verification before an
  optional `0600` save (or an existing environment key), the local model card
  for Whisper (status, explicit download, retry on failure), user-local fcitx5
  addon status/install (never restarting fcitx5), the generated dictation shortcut
  snippet with its one load line and manual check, read-only diagnostics and
  the autostart default. Finishing marks `~/.warp/scribe/onboarding.json`
  complete; skipping never does and leaves a Continue setup route in History/
  Settings. New keys are never displayed after entry and an environment
  `ELEVENLABS_API_KEY` takes precedence without being copied.
  Finish requires a key + addon + snippet for the cloud engine, or the verified
  model + addon + snippet for the local engine on Linux (model + platform
  readiness on Windows). Skip keeps the selected engine in settings but never
  marks onboarding complete.
- **A non-focusing overlay.** A Wayland layer-shell card (`KeyboardInteractivity
  ::None`, pointer-transparent, never activated) shows preparing, listening
  with the Listening heading, 13-band levels and larger live partial text (up
  to two lines, no brand or engine label),
  transcribing, done/copied,
  no-speech and error states. A five-second watchdog hides an overdue active
  card if the core stops reporting while the process stays alive, and a fresh
  report restores it. `show_popup = false` turns it off; `reduce_motion`
  disables animation. A compositor without layer-shell gets no overlay rather
  than a focus-stealing fallback. On Windows the same transparent rounded card
  and shadow float on a transparent, topmost, click-through window
  (DirectComposition, never activated). The microphone glyph and 13-band meter
  are compact, and batch mode collapses the overlay to a pill showing only the
  microphone glyph and the animated 13-band meter, with no text. On Linux the
  card/HUD background is 85% opaque; Windows keeps it opaque.
- **Recognizer controls for the selected engine and mode.** For ElevenLabs
  live: Scribe Realtime with model fallback, commit strategies, VAD threshold,
  keyterms, secondary languages, background filtering, multilingual mode,
  keepalive and reconnect context. For cloud batch: `language`, `keyterms` and
  the Scribe batch options (`batch_no_verbatim`, `batch_numbers_format`,
  `batch_tag_audio_events`). For the local engine: the model selector, model
  card, inference threads, final beam, adaptive encoder window, inference
  device (CPU or optional Vulkan GPU), `whisper_language`, `keyterms` and max
  session, with the whole-WAV final beam in batch mode (the Scribe batch
  options do not apply; see
  [Configuration](docs/configuration.md#local-whisper-medium-engine)).
- **Safe fallback under T06 Option A.** The owner approved clipboard-only for
  no-input-context and focus-loss cases in v0.1: Warp Scribe records, copies
  the text once with `wl-copy`, and reports `copied`; it never sends a synthetic
  paste chord. The guarded paste prototype stays compiled behind a disabled
  seam and is never called.
- **Nothing lost.** Every take is spooled to a private WAV while recording.
  Successful and empty takes delete their WAV; failed takes keep it for
  `retry-last` (Scribe batch by default, or the verified local model when the
  local engine is selected or the retry fallback applies), with 7-day/200 MB
  pruning that always keeps the
  newest failed take. A retry writes an **empty** `0600` `<take>.txt`
  metadata-only finished marker (no transcript text), delivers at most once,
  records the recovered text in history when history is enabled (once, with
  source `retry-last`; usage reflects the stored entries), and deletes the WAV
  on success.
- **History, search, usage and re-paste.** Local text + metadata only (never
  audio paths), newest-first Turkish-lenient search, retention, copy/paste and
  clear/delete actions, plus local usage totals. The History view lists entries
  newest-first, filters with the Turkish-lenient search, shows the full
  selectable transcript with metadata (started/ended, duration, model,
  language, optional outcome/source/error), copies to the clipboard, deletes
  one entry, clears through a two-step exact-count confirmation and shows the
  usage line. Paste hides the window, waits for the previous app to regain
  focus, then inserts once through the focus-token addon (or copies with a
  safe message if the target/token cannot be confirmed, reopening the window
  on a copy fallback or error). The same actions are available from the CLI
  (`history`, `history search`, `history clear`, `usage`, `copy-last`,
  `paste-last`).
- **Quiet while dictating.** Playing MPRIS players are paused (or muted when
  they cannot pause) before the microphone opens, recorded in a crash-safe
  `0600` ticket, released after the take, and recoverable after a crash or
  from the tray's Resume media action. Device/sink volume is never touched.
  Missing players or a failure never fails dictation.
- **Feedback you can turn off.** Start/stop/error cues are generated and cached
  privately and are owned by the session lifecycle (start when listening
  begins before the provider connection; stop on entering transcribing before
  the drain; error on failure). Failures raise at most one desktop
  notification with a Retry action (or a plain bounded fallback); lost-live
  and clipboard-copy notices also go to generic desktop notifications with
  the fixed `Dictation notice` headline and no Retry action. No notification
  contains a transcript, key, track title or window title. Tones, popup,
  media pause and notification behavior are controlled by settings.
- **Diagnostics without a running app.** `warp-scribe-cli doctor [--json]
  [--online]` explains common failures with stable check ids and hints;
  `verify-key` proves the key with a free realtime handshake that uploads no
  audio. With `engine = whisper`, doctor also reports the pinned model state
  (`local_model`) and CPU/thread readiness (`local_runtime`); a missing key is
  an OK info note for the local engine and doctor never downloads the model.
  Neither starts the app, touches the microphone or prints the key.
- **Own data only.** Warp Scribe keeps its settings, key, history and
  recordings under `~/.warp/scribe`; the explicitly downloaded local model (if
  any) lives under `~/.warp/scribe/models/`. It does not import another app's
  data.

## Platform status

- **Linux (released, v0.1):** supported target Linux with a Wayland desktop and
  fcitx5 5.1.x.
  The provided dictation shortcut snippet (default Right Alt) and overlay target a Hyprland session with
  wlroots layer-shell and foreign-toplevel support; the tray needs a
  StatusNotifierItem host; media pause uses generic MPRIS.
- **Windows (slice implemented; no release published yet):** targets Windows 11
  x64 (no ARM64 in this slice) with native Windows backends for capture,
  input/focus, tray, overlay, media, cues, notifications and autostart behind
  the shared headless core. It builds `warp-scribe.exe` (GUI) and
  `warp-scribe-cli.exe` (console) and does not use or install the fcitx5 addon
  or the Hyprland snippet. No v0.1 tag, release asset or suite pin
  contains the Windows slice yet; T45 gates the first Windows release. The
  Windows artifacts are unsigned unless a signing certificate is supplied, so
  SmartScreen may warn on first run.
- The app never edits `~/.config/hypr/*`, never restarts fcitx5 on its own and
  never writes root-owned fcitx5 directories. The dictation shortcut snippet is generated
  for the owner to load; addon installation defaults to the user-local route.
- Warp Scribe writes only its own `~/.warp` tree and never modifies another
  app's files, addon or service.

## Requirements

- Linux Wayland session. Hyprland 0.57+ (Lua config) for the provided Right
  Alt hold snippet; layer-shell for the overlay. Other Wayland compositors may
  work for the tray/main window/clipboard fallback but are not the verified
  target.
- fcitx5 5.1.x with its session D-Bus service, plus the Warp Scribe addon
  payload installed user-locally (`warp-scribe-cli addon install`). An addon
  restart is an owner action.
- PipeWire tools: `pw-record` for capture, `pw-play` for tones (optional;
  missing tones never fail a take), `wl-clipboard` (`wl-copy`; `wl-paste` for
  the reserved restore path), and `notify-send` for failure notifications and
  lost-live/copy notices (optional; missing notifications never fail a take).
- A StatusNotifierItem host for the tray (for example the Omarchy/Quickshell
  shell); without one the app keeps running without a tray.
- **Cloud engine:** an ElevenLabs account and API key. Audio is sent to
  ElevenLabs Scribe; see [Privacy](docs/privacy.md).
- **Local engine (optional):** a pinned Whisper model
  (`ggml-medium-q8_0.bin` default, 823,369,779 bytes, about 0.8 GB; also
  `ggml-medium-q5_0.bin`, `ggml-large-v3-turbo-q5_0.bin` and
  `ggml-small-q8_0.bin`) downloaded on request or placed in
  `~/.warp/scribe/models/`, a CPU (or the GPU when built with the optional
  `vulkan` feature), and about 1.6 GB class RAM for the default model while
  loaded. Nothing is downloaded automatically. No model is bundled in
  either release format.
- For the Windows slice: Windows 11 x64. No fcitx5, PipeWire, wl-clipboard,
  Hyprland or CMake addon prerequisites apply; packaging uses `warp-installer`
  from a suite checkout.
- To build the Linux app from source: the Rust channel pinned in
  `rust-toolchain.toml` (currently 1.100) and, for the addon, CMake plus fcitx5
  5.1.x development headers (for example `cmake g++ fcitx5-modules-dev
  libfcitx5core-dev libfcitx5utils-dev libfcitx5config-dev` on Ubuntu 24.04;
  fcitx5 5.1.24 is verified locally). The bundled whisper.cpp build needs
  CMake and a C++ toolchain; the vendored whisper-rs-sys fork in
  `vendor/whisper-rs-sys` uses checked-in bindings, so no LLVM/libclang is
  needed. The GPUI Linux dependencies are
  Wayland/xkbcommon/XCB, Vulkan and Fontconfig headers. To build the Windows
  slice from source, use the pinned Rust channel with its MSVC toolchain plus
  CMake and a C++ toolchain for the bundled whisper.cpp (`winget install
  Kitware.CMake` and the Visual Studio C++ build tools); no LLVM is needed.
  See `vendor/README.md` for the fork's provenance and local changes.

## Install

The suite owns packaging and per-user installation for both platforms; the
app repository owns its source, version, manifest and packaging assets. The
Linux deliverables use the same bundle layout:

```text
warp-scribe-<version>-linux/
  bin/warp-scribe
  bin/warp-scribe-cli
  applications/warp-scribe.desktop   (Exec=__WARP_SUITE_BIN__/warp-scribe)
  icons/hicolor/.../apps/warpscribe.png + scalable/apps/warpscribe.svg
  LICENSE, NOTICE
  share/warp-scribe/fcitx5/libwarp_scribe_commit.so
  share/warp-scribe/fcitx5/warp_scribe_commit.conf
  share/warp-scribe/LICENSE, share/warp-scribe/NOTICE
```

The Windows deliverable is a portable ZIP:

```text
warp-scribe-<version>-windows-x64.zip
  warp-scribe.exe        GUI: tray, overlay, main window
  warp-scribe-cli.exe    console client
  LICENSE, NOTICE        MIT licence and provenance notices
  warp-scribe.ico        app icon
  README.txt             portable use, unsigned-build and Linux-only boundaries
```

The ZIP runs without installing; nothing is installed system-wide and no
administrator rights are needed. For Start Menu shortcuts, registry
integration and updates, install it through the combined suite, team channel
or `warp-installer install --local`. There is no settings seed: Warp Scribe
creates its own `%USERPROFILE%\.warp\scribe` state on first run.

None of these deliverables contains a Whisper model. The binaries are
larger than the pre-local-engine builds because whisper.cpp is compiled in, but
the ~0.8 GB model is a separate, explicit download in Settings → Dictation /
onboarding (or a manual placement under `~/.warp/scribe/models/`).

### Through the warp-installer engine (recommended)

The `warp-installer` engine owns the build, packaging and per-user install. From a
warp-suite checkout with `warp-installer` built (`cargo build --release -p
warp-installer`; the binary is `.build/target/release/warp-installer`, on PATH as
`warp-installer` below):

```sh
# local release packaging: flat assets for this host under the app's dist/
warp-installer build --standalone --root ../warp-scribe
# suite-local build into the suite's dist/linux-x64/warp-scribe/:
warp-installer build --app warp-scribe
```

In standalone mode the engine builds both bins with `--locked`, stamps the
version facts, calls `scripts/build-addon` on Linux (and stages the declared
Windows extras) and writes `dist/warp-scribe-<version>-linux.tar.gz` or
`dist/warp-scribe-<version>-windows-x64.zip`. It requires a clean app checkout unless
`--allow-dirty` is passed.

The combined suite installer is `warp-installer`-driven. On Linux, extract
`warp-suite-<version>-linux.tar.gz` and run `./bundle-install.sh`: the shim
calls the bundled `warp-installer` (`bin/warp-installer install --bundle .`), which copies
both binaries to `~/.local/bin`, the desktop entry to
`~/.local/share/applications` (resolving `__WARP_SUITE_BIN__`), icons to
`~/.local/share/icons/hicolor`, and the `share/warp-scribe/` payload to
`~/.local/share/warp-scribe/` (including its `LICENSE`/`NOTICE`); it registers
the apps and records every installed path in `~/.warp/bundle-install.json`. No
root is needed and no system fcitx5 directory is written. Uninstall removes
exactly the recorded files and registry entries and leaves other `~/.warp`
data alone:

```sh
# from the extracted combined suite bundle:
./bundle-install.sh --uninstall          # calls `warp-installer`'s uninstall --bundle
# or, with the installed `warp-installer`:
warp-installer uninstall --bundle
```

On Windows, extract the combined suite ZIP and run `install.cmd` (the shim
calls `warp-installer.exe install --bundle <folder>`); `uninstall.cmd` calls
`warp-installer.exe uninstall --bundle`. `warp-installer` installs under
`%LOCALAPPDATA%\Programs\warp-suite` and records what it wrote in
`%USERPROFILE%\.warp\bundle-install.json` so uninstall removes those files and
registry entries too.

Team machines consume the internal team channel through the same engine:
`warp-installer update --channel <channel>` installs missing apps and updates apps whose
artifact digest changed (`--only-missing`, `--app <name>` and `--adopt` are
available); the producer publishes with `warp-installer channel publish <channel>`.
The channel repository URL is local configuration in `~/.warp/channels.json`.

The build hook `scripts/build-addon <bundle-root>` builds the fcitx5 addon
through CMake using the installed fcitx5 5.1.x headers and stages the payload
above; the reusable app release workflow and the suite engine call the same
hook. See [Addon README](addon/README.md).

### From the app release tarball (Linux)

The app's release workflow (tag `v<version>` matching `version.toml`) calls the
reusable suite `app-release.yml` workflow, which builds with the engine's
`build --standalone` and publishes `warp-scribe-<version>-linux.tar.gz` plus
`SHA256SUMS` with both binaries, the desktop entry, icons, the addon payload
under `share/warp-scribe/` (including its `LICENSE`/`NOTICE`) and top-level
`LICENSE`/`NOTICE`. The published v0.1 releases have no Windows asset, and the
Linux tarball has no app-owned installer script:

```sh
tar -xzf warp-scribe-<version>-linux.tar.gz
cd warp-scribe-<version>-linux
./bin/warp-scribe --version        # support line before any lock/window/core
./bin/warp-scribe-cli doctor       # read-only diagnostics (app not required)
./bin/warp-scribe-cli addon install  # user-local payload + loader drop-in
# restart fcitx5 yourself when addon status says a restart is needed
./bin/warp-scribe                  # or ./bin/warp-scribe --background (tray only)
```

For a standalone extraction the addon payload is found at
`<exe-dir>/../share/warp-scribe/fcitx5` (the extracted `share/` tree) unless it
was already installed under `$XDG_DATA_HOME/warp-scribe/fcitx5`. The tarball's
desktop entry keeps the suite `Exec=__WARP_SUITE_BIN__/warp-scribe` placeholder;
use the suite installer for desktop integration, or copy the entry and replace
the placeholder with the absolute `bin/warp-scribe` path yourself.

### From the app release ZIP (Windows)

The release workflow's Windows job runs through the same reusable workflow,
which builds with the engine's standalone build and produces
`warp-scribe-<version>-windows-x64.zip` with both executables, `LICENSE`,
`NOTICE`, the icon and `README.txt`; the reusable workflow writes one
`SHA256SUMS` covering exactly the attached Linux tarball and Windows ZIP.
There is no per-app setup exe; desktop integration and uninstall on Windows go
through `warp-installer` (combined suite, team channel or `install --local`).

No Windows tag or published Windows asset exists yet; T45 gates the first one.
For a local dry run on Windows use `warp-installer build --standalone --root
../warp-scribe` from a warp-suite checkout, or the release workflow's safe
`dry_run` dispatch (see [Development](#development)). Extract the portable ZIP
and run `warp-scribe.exe`; the console client in the same folder answers
`warp-scribe-cli.exe --version` and `warp-scribe-cli.exe doctor`. The fcitx5
addon and Hyprland snippet are Linux-only and are not part of the Windows build.

### First run, key and onboarding

The guided first-run onboarding is implemented (T32) as a page in the main
window, not a blocking modal. A fresh HOME (no completion marker) opens it at
launch; completing it writes the private `~/.warp/scribe/onboarding.json`
marker (`0600`; a missing, malformed or newer-version marker means "not
completed"). Skipping or dismissing never marks it complete and leaves a
Continue setup banner/route from History and Settings; Settings → General also
has **Open setup** to reopen it. Onboarding covers:

- **Engine choice:** **Cloud (ElevenLabs)** or **Local (Whisper)**. It
  opens with the current `engine` value, so a fresh installation starts on
  Cloud. The choice is written to `engine`; Skip keeps it in settings but never
  marks onboarding complete. The page and its cards stay on one setup flow;
  with the local engine selected, the API-key card is skipped and the model
  card appears instead.
- **Welcome and disclosure:** what Warp Scribe does, that microphone audio
  goes to ElevenLabs and can count against the account's plan/usage on the
  cloud route, or that with the local route audio stays on the device, needs
  no API key and uses no cloud credits, that
  successful/empty takes delete their WAV while failed takes stay for retry,
  that Warp Scribe keeps its own history and recordings, and that the app never
  edits `~/.config/hypr` or restarts fcitx5.
- **API key (Cloud engine only):** enter a new key in a masked field; **Verify & save** checks it
  in memory with the free realtime handshake (no audio upload) through the
  background `PanelServices` seam and only calls `key::store` (`0600`) after a
  valid result. A rejected key leaves the stored key/file untouched and is
  never echoed. **Verify current key** verifies the existing environment/file
  key. An `$ELEVENLABS_API_KEY` key is reported as present and used directly,
  never copied into the key file; the key value is never displayed after entry.
- **Local model (Local engine only):** shows the pinned model state (missing,
  downloading with progress, ready/verified, or invalid) with an explicit
  **Download** action and retry after failure; the download runs in the
  background through `PanelServices` and reports progress from the `.part`
  file. Nothing downloads until you press it. A missing/invalid model explains
  what is needed, and placing the pinned file manually under
  `~/.warp/scribe/models/` also works. There is no model picker.
- **Addon:** read-only status and **Install addon** for the user-local payload,
  `.conf` and discovered systemd user drop-in; installation runs only
  `systemctl --user daemon-reload` when the drop-in changes and never restarts
  fcitx5. A restart-needed state is shown for the owner to restart fcitx5;
  unavailable routes show the manual fallback steps.
- **Dictation shortcut:** Settings → General records a function/navigation
  key or modifiers plus one key (default Right Alt) and resets to Right Alt;
  onboarding generates the Hyprland snippet for that selection with the
  installed CLI path, shows its path and layout variant handling, the one load
  line to add at the end of `~/.config/hypr/hyprland.lua`, and the manual
  hold/release check. It writes only under `~/.warp/scribe/hyprland/`.
- **Diagnostics and autostart:** read-only doctor results with hints;
  `start_at_login` defaults on and its row takes effect live.
- **Finish/skip:** **Finish setup** requires the cloud key, addon (loaded or
  restart-needed) and generated snippet for `elevenlabs`; for `whisper` it
  requires the verified local model plus the addon and snippet (on Windows:
  model ready plus platform readiness) and no API key. When not ready it
  explains what is missing and lets you skip. Finishing opens History and
  never shows the flow at launch again.

The underlying CLI commands remain available:

- Put the key in `$ELEVENLABS_API_KEY` or save it at
  `~/.warp/scribe/api-key` with mode `0600` (the app reads the environment
  first). See [Configuration](docs/configuration.md#key-precedence-and-storage).
- Check it with `warp-scribe-cli verify-key` (free realtime handshake, no
  audio) or `warp-scribe-cli doctor --online`.
- `warp-scribe-cli config path` prints the resolved files; `config check`
  parses settings and reports key presence/source without printing the key.
- `warp-scribe-cli settings`/`settings get`/`settings set` read or change
  settings through the running app (T34); `warp-scribe-cli retry-last` runs the
  newest failed-take retry.
- `start_at_login` defaults to true, so launching the app creates the user
  autostart entry with `--background`. Closing the main window leaves the app
  in the tray by default.
- `warp-scribe-cli addon install` installs the user-local addon payload, the
  `.conf` fcitx5 reads and the user systemd drop-in for the discovered fcitx5
  unit. It never restarts fcitx5; `addon status` tells you when a restart is
  needed and prints manual fallback steps if no user systemd route is
  available. `addon uninstall` removes only owned files and the managed
  drop-in, and `addon install --dry-run` shows the plan without writing.

### Local Whisper Medium engine

Select the engine in **Settings → Dictation** or the onboarding page, or with
`warp-scribe-cli settings set engine whisper` while the app is running.
`~/.warp/scribe/settings.json` holds `engine` (`"elevenlabs"` default, or
`"whisper"`), `fallback_to_local` (default `false`) and `dictation_mode`
(`"live"` default, or `"batch"`), plus the Scribe batch options. An idle
engine or mode change applies to the next take; during a take only `keyterms`
may change.

- **Models:** four pinned whisper.cpp files under `~/.warp/scribe/models/`,
  selected with `whisper_model`: `medium_q8_0` (default,
  `ggml-medium-q8_0.bin`, 823,369,779 bytes, SHA-256
  `42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502`),
  `medium_q5_0` (`ggml-medium-q5_0.bin`, 539,212,467 bytes),
  `large_v3_turbo_q5_0` (`ggml-large-v3-turbo-q5_0.bin`, 574,041,195 bytes)
  and `small_q8_0` (`ggml-small-q8_0.bin`, 264,464,607 bytes). All are from
  `https://huggingface.co/ggerganov/whisper.cpp/resolve/main/<file>` and each
  has its pinned size and SHA-256 in `whisper/model.rs`. For better performance
  on a slow laptop the recommended order is `medium_q5_0`, then `small_q8_0`
  (lower accuracy); `large_v3_turbo_q5_0` is the accuracy choice for long
  recordings and usually slower on short takes. There is no arbitrary file
  picker. The download is explicit only (Settings → Dictation or the
  onboarding model card): it streams to a private `.part` file, checks size
  and SHA-256, then renames it atomically; any failure removes the partial.
  You can instead place a pinned file there yourself, including offline. There
  is no CLI download command; `doctor` reports the selected model's state and
  never downloads it. A missing, partial or invalid selected model makes local
  dictation refuse to start with a clear sentence.
- **Performance settings:** `whisper_threads` (`auto` default, or 1–16; 6–8 is
  the recommended starting point on a hybrid 15 W U-series laptop such as an
  i7-1355U), `whisper_beam` (1–8, default 5; 1–2 recommended for speed),
  `whisper_adaptive_audio_ctx` (default false; when on, takes shorter than 30 s
  encode only their own length plus a small margin — recommended for short
  batch takes) and `whisper_device` (`cpu` default, or `vulkan` when the app
  is built with the optional `vulkan` Cargo feature; the GPU path falls back
  to CPU if unavailable). All apply to the next take. For faster runs keep the
  laptop plugged in and use the OS performance power profile; Warp Scribe
  never changes OS power settings.
- **Resources and footprint:** in-process whisper.cpp via `whisper-rs`.
  CPU inference runs on one worker thread with an automatic thread budget
  (logical CPUs, capped at 16) unless `whisper_threads` overrides it. The default model
  is about 0.8 GB download and 1.6 GB class RAM while loaded; the optional
  models are about 0.5 GB, 0.6 GB and 0.3 GB. whisper.cpp is compiled into the
  app binaries, so they are larger; no model is ever bundled. With
  `cargo build --features vulkan` (Vulkan headers and `glslc` required) the
  engine can use the Vulkan GPU, typically the integrated Intel device.
- **Live behavior (live mode only):** segmentation defaults, not settings —
  16 kHz mono 100 ms audio, trailing silence 0.6 s at RMS below 0.01 (with at
  least 1.0 s buffered and 0.35 s of speech) finalises, longest segment 25 s,
  previews every 5 s of audio over the last 8 s at beam 1, finals at
  `whisper_beam` (default 5) with temperature 0 and no temperature fallback,
  no previous-text conditioning, and a prompt of keyterms plus the last 30
  normalized context words. Previews only update the overlay/active segment
  and never enter the transcript; finals are injected in order. Stops flush
  the remaining buffer only when at least 0.5 s is buffered and the speech
  gate passed. Silence or too-short audio produces no output. This is not a
  streaming recognizer: previews refresh periodically and final text arrives
  at the segment boundary.
- **Language and keyterms:** `whisper_language = "auto"` lets Whisper detect
  the language and transcribe with it; a fixed 2–3 letter code such as `tr`
  pins it. This is separate from the ElevenLabs `language`, so switching
  engines never rewrites the other language. `keyterms` act as
  Whisper prompt/hotwords (the same limits as in the cloud path). The
  Scribe-only settings (model, commit strategy, VAD threshold, secondary
  languages, background filter, multilingual mode, keepalive, reconnect
  context) are hidden for the local engine and have no effect on it.
- **No key, no audio upload:** the local route needs no API key and sends no
  dictation audio over the network. The only local-route network action is
  the explicit model download from Hugging Face. History still stores text +
  metadata only (never audio paths), and status/history record the selected
  model (`whisper-medium` for `medium_q8_0`, `whisper-medium-q5_0`,
  `whisper-large-v3-turbo` or `whisper-small`).
- **Batch and retry fallback:** `dictation_mode = "batch"`, `transcribe --file`
  (batch or realtime), `retry-last` and failed-take recovery use the same
  local model when `engine = "whisper"`; local batch transcribes the whole WAV
  once at the final beam, with no live gate, previews or Scribe batch options.
  With `engine = "elevenlabs"`,
  `fallback_to_local = true` lets only a failed take's retry (UI Retry /
  `retry-last`) use the verified local model instead of cloud batch; it is off
  by default. If the model is missing or invalid, retry behaves as before
  (cloud). If a local retry also fails, the WAV stays spooled and there is no
  automatic cloud retry. Mid-take reconnect stays on the cloud engine and
  never switches engines; take-start cloud errors are not recovered by local.
- **Switching back to cloud:** set `engine` to `elevenlabs` and make sure an
  API key is configured (environment or `~/.warp/scribe/api-key`). If the app
  started without a key and you save one in this session, restart Warp Scribe
  so the core picks it up. The local model stays under
  `~/.warp/scribe/models/` until you delete it.

### Dictation shortcut and Right Alt binding

The app generates a standalone native Hyprland Lua snippet at
`~/.warp/scribe/hyprland/warp-scribe.lua` (onboarding's dictation shortcut
card generates it, and Settings → General → Open setup reopens that page; the
seed is [`examples/hyprland/warp-scribe.lua`](examples/hyprland/warp-scribe.lua)). It
unbinds the stock `ALT + Alt_R` dictation pair, binds physical Right Alt press
to `warp-scribe-cli start` and release to `stop` (or the AltGr
`ISO_Level3_Shift` variant as appropriate), consumes no keys, and handles a
config reload mid-hold. Add this one line at the **end** of
`~/.config/hypr/hyprland.lua`, after Omarchy's defaults and your
`bindings.lua`, then reload Hyprland yourself:

```lua
dofile(os.getenv("HOME") .. "/.warp/scribe/hyprland/warp-scribe.lua")
```

Warp Scribe never writes or edits `~/.config/hypr/*`, never uses Hyprland IPC
or `hyprctl`, and never arms a toggle binding at Alt + Space; the CLI `toggle`
remains available for your own binding. The snippet and the manual check are
documented in [ADR 0003](docs/adr/0003-right-alt-binding.md) and
[examples/hyprland/README.md](examples/hyprland/README.md). Onboarding's card
generates the snippet with the installed CLI path, reports US/AltGr/mixed
layout handling, shows the one load line and the manual hold/release check,
and refuses to write through a symlink. Doctor's `keybinding` check warns if
the generated snippet is missing or incomplete and prints the load line; the
seed can still be copied into place manually with the installed CLI path.
Owner-assisted live Right Alt validation remains recorded per T05.

The shortcut is selectable on both platforms through the `shortcut` setting
(Linux default `right-alt`, Windows default `ctrl+shift+space`): Settings →
General → **Dictation shortcut** records a combination and offers **Reset to**
the platform default. On **Windows** the app uses only the standard
`RegisterHotKey` mechanism: one press starts dictation and the next press
stops it; there is no low-level keyboard hook, no hold-to-talk and no AltGr
handling. Right Alt alone and Windows-key combinations cannot be registered,
so they are refused there, and a combination already reserved by Windows or
another app shows an error in the Settings row. On **Linux** `right-alt`
retains the layout-aware, non-consuming snippet above; any other value is a
consuming hold bind, the generated snippet writes the selected Hyprland key
string, and you reload Hyprland after changing it. Bare letters/digits and
some modifier-only shortcuts are refused; a combination already grabbed by
Hyprland cannot be captured in the app. The one normalized setting is shared
by both platforms, and the CLI accepts the same strings, e.g.
`warp-scribe-cli settings set shortcut ctrl+shift+space`.

## Dictation, focus safety and recovery

### Injection modes

| Setting | With a focused fcitx5 context | Without one / live lost |
|---|---|---|
| `auto` (default) | Live preedit and commits through the token. | Record; at stop insert once through the token if the same target still has a fresh token, otherwise copy once (clipboard-only). |
| `live` | Live only. | Never paste; copy the transcript/remainder once and report the state. |
| `deferred` | Record and insert once at stop through the token if still current, else copy. | Same. |
| `clipboard` | Never touch the addon: record the take and copy the finished transcript once at stop. | Same; works with no focused window or Warp Scribe focused. |
| `overlay` | Never touch the addon: record the take, auto-copy the finished transcript and show it on the interactive overlay with Copy and New dictation actions. | Same; works with no focused window or Warp Scribe focused. |

`hold_live = false` makes the Right Alt `start`/`stop` pair deferred in `auto`
(and `live_disabled` in `live`); `toggle` stays live-capable. `live_preedit`
controls the underlined partial. The T06 Option A safety decision means v0.1
never sends a synthetic Ctrl+V/Ctrl+Shift+V: no-context and focus-loss cases
copy the text and say so. `status --json` reports `last_outcome` (`committed`,
`copied`, `nothing`), and the overlay/tray/main window show `Copied`/`copied`
honestly. `clipboard = "restore"` and `paste_settle_ms` are inert until an
approved paste route exists.

In `dictation_mode = "batch"` there is no live transcript: `auto`, `live` and
`deferred` all take the deferred end-of-take path, the finished transcript is
inserted once at stop (or copied once, clipboard-only, when the target is gone
or has no input context), `clipboard`/`overlay` copy once at stop without
inserting, and `live_preedit`/`hold_live` have no effect.

`inject = "clipboard"` is the explicit clipboard-only mode: it never calls
`SendInput` or sends a synthetic key chord on Windows, and never touches the
fcitx5 addon on Linux. The take records normally (overlay, tones, media pause,
history and spool semantics); live partials stay overlay-only, and `stop`
copies the finished transcript to the clipboard once (`last_outcome =
"copied"`). History re-paste and `retry-last` also copy instead of inserting.
This is the recommended Windows mode when corporate policy or AV/EDR should
not see synthetic input; the keyboard shortcut hook still applies for the
trigger.

`inject = "overlay"` does the same copy-only capture and adds a persistent
microphone plus an interactive result card. The microphone is shown as soon
as the app starts with overlay mode selected (and immediately when overlay is
chosen), returns whenever the overlay is idle, and is restored after a
cancelled or result-less take. The finished transcript is auto-copied once,
shown on the overlay with **Copy** and **New dictation** buttons, and
collapses back to that microphone after `overlay_collapse_secs` (default 8,
range 2–120 s). Hovering never opens it or postpones the collapse. Clicking
the idle microphone starts dictation; clicking a collapsed result microphone
expands the result card again. The microphone is a true 64×64 circle with no
drop shadow or stray border line above it. On Windows, dragging the microphone
moves the overlay to another screen position and remembers the drop point,
including a fast flick released immediately (Linux layer-shell drag is not
implemented). **New dictation** starts a new take.
The result/microphone overlay is pointer-interactive but still never requests
keyboard focus; active cards stay click-through except for their cancel X.
While overlay-mode dictation is preparing or recording, the card is
interactive and shows an **X** at its right edge for both cloud and local
engines. Clicking it cancels the take immediately: capture closes, the pending
text is discarded without copying, the private WAV is deleted and no history
or transcription is produced; the overlay shrinks back to the standby
microphone. With the local Whisper engine selected, the `Transcribing…` card
likewise shows an **X**; clicking it aborts the local finalisation, discards
its pending text and private WAV, and returns the overlay to the standby
microphone without copying or adding history. Cloud transcribing remains
click-through and non-cancellable. History re-paste and `retry-last` also copy instead of inserting. If
`show_popup = false`, overlay mode still auto-copies but no interactive
overlay appears.

The fcitx5 addon is `warp_scribe_commit` / `libwarp_scribe_commit.so`, object
`/warp_scribe`, interface `io.github.enginkirmaci.WarpScribe1`; see
[ADR 0002](docs/adr/0002-focus-token.md). The old `/scribe` addon coexists and
is never touched.

### Failed takes and retry

A failed take keeps its WAV under `~/.warp/scribe/recordings/`; a successful or
empty take deletes its WAV. Nothing retries automatically: the tray's Retry
failed take action (or the notification Retry action, or
`warp-scribe-cli retry-last`) batch-transcribes the newest failed WAV once
through the selected engine: Scribe batch for `engine = "elevenlabs"`, or the
local Whisper model when the local engine is selected or the
retry-only `fallback_to_local` applies to a verified local model,
writes an **empty** `0600` `<take>.txt` metadata-only finished marker (the
file holds no transcript text), delivers once (in v0.1 the T06 route copies it
to the clipboard), records the recovered text in history when history is
enabled (once, with source `retry-last`; usage sums the stored entries), and
deletes the WAV on success. Markers are `0600` and
never pruned; a second retry of the same take is a quiet no-op. Pruning keeps
7 days / 200 MB and always keeps the newest failed take. `retry-last` is
app-required and implemented in T34; see
[CLI reference](docs/cli.md).

`fallback_to_local` (default `false`) only applies while
`engine = "elevenlabs"`. A missing/invalid local model means retry uses the
cloud path as before; a failed local retry leaves the WAV spooled and does not
automatically retry through the cloud. Mid-take reconnects and take-start cloud
errors never switch to the local engine.
On the cloud path the retry sends the current batch options from settings
(`language`, `keyterms`, `batch_no_verbatim`, `batch_numbers_format`,
`batch_tag_audio_events`) and falls back from `scribe_v3` to `scribe_v2` on a
model refusal. A retry that falls back to the local engine uses
`whisper_language` instead of the cloud `language`.

### History, search and re-paste

`~/.warp/scribe/history.json` stores text + metadata only (id, start/end
timestamps, model, language, text, duration and optional outcome/error/source);
audio paths never enter it. It is `0600`, written atomically, defaults to 30
days / 1,000 entries, supports newest-first Turkish-lenient search (`İ`, `I`,
`ı`, `i` compare as `i`), clear, and local usage totals for this month (UTC)
and all time. A corrupt or unknown-version file is copied to
`history.json.bak` and a fresh history starts; `history = false` stops new
writes without deleting the file. The History view lists stored entries
newest-first, filters with the Turkish-lenient search (empty query shows all;
an unmatched search says no entries match), shows the selected entry's full
selectable transcript and metadata (started/ended, duration, model, language,
optional outcome/source/error), supports keyboard list navigation, Copy,
Paste, Delete and a two-step clear with the exact count, and shows the usage
line; empty history shows a no-dictations-yet state and never audio paths. The
Paste action hides the main window, lets the previously focused app regain
focus, waits a settle delay, then calls the core's target/token-verified
re-paste path once: a committed insert leaves the window hidden with the
external target focused; a clipboard-copy fallback or error reopens History
with the safe notice/error; Paste is disabled while a take is running. The
same behavior is available from the CLI commands `history [--json] [--limit N]`,
`history search <text>`, `history clear [--yes]`, `usage [--json]`,
`copy-last [--id <entry>]` and `paste-last [--id <entry>]` (T33/T34).
`history clear` counts through the running app and only clears with
`--yes`. `paste-last` is target/token-verified: it inserts once through the
fcitx5 focus-token addon, or copies once to the clipboard with a safe reason
when the external target/focus token cannot be confirmed (or the target is
Warp Scribe itself); it never pastes into a Warp Scribe window, never does
both, and never prints the transcript.

### Media, tones and notifications

- `pause_media = true` (default) pauses playing MPRIS players before capture
  opens, mutes those that cannot pause, remembers only players that were
  playing in `media-pause.json` (`0600`, versioned, id-matched), holds the
  ticket across crashes, releases after the take (2 s delay), and skips players
  the user resumed or whose track changed. A player that disappears or errors
  never fails dictation; device/sink volume is never touched. The tray offers
  Resume media while players are held. Turn it off with `pause_media = false`;
  leftover tickets are still recovered.
- `tones = true` plays generated start/stop/error cues cached under
  `~/.warp/scribe/cues/` (48 kHz mono 16-bit WAV, `0600`). The session owns
  the timing: the start cue plays as listening begins (after capture opens,
  before the provider connects), the stop cue plays on entering Finalising
  before the drain, and the error cue plays on failure. Missing `pw-play`
  warns once and never aborts dictation; `tones = false` silences all cues.
- A failed take raises at most one desktop notification with a Retry action
  when the notification server supports actions (plain bounded fallback
  otherwise); the headline is `Dictation failed`. Lost-live, focus-change,
  clipboard-copy and insertion-failed router notices also go to the generic
  desktop notifier with the fixed `Dictation notice` headline and no Retry
  action. Bodies are bounded, whitespace-collapsed safe sentences — never a
  transcript, key, track title or window title. Notifications still appear
  when `show_popup`/`tones` are off. No Omarchy shell helper is used.

## CLI quick reference

Two binaries: `warp-scribe` (GUI/core/tray/overlay) and `warp-scribe-cli`
(console client, links core directly, no GPUI). Current CLI commands:

| Command | Purpose |
|---|---|
| `warp-scribe-cli start` / `stop` / `toggle` / `quit` | Lifecycle against the **running** app; never auto-launch. |
| `warp-scribe-cli status [--json]` | Phase, elapsed, model (the selected local model id for the local engine, `scribe_v3` for cloud batch), live capability/fallback, last error/transcript, spool, last outcome, retry available, held players. |
| `warp-scribe-cli addon status [--json]` | Read-only addon install/loader/loaded state, route, restart-needed, manual steps. |
| `warp-scribe-cli addon install [--dry-run] [--json]` | Install user-owned payload, `.conf` and discovered systemd drop-in; idempotent; never restarts fcitx5. |
| `warp-scribe-cli addon uninstall [--json]` | Remove owned addon files and managed drop-in only. |
| `warp-scribe-cli doctor [--json] [--online]` | Read-only checks with stable ids/hints; any fail exits 1; `--online` verifies the key without audio. With `engine = whisper` it adds `local_model` and `local_runtime`; never downloads the model. |
| `warp-scribe-cli verify-key` | Cloud key check: realtime handshake; prints `valid` or the reason; no audio upload; exit 0 only when valid. Remains cloud-only even with the local engine selected. |
| `warp-scribe-cli config path` / `config check` | Standalone paths; settings parse warnings and key presence/source (never the value). |
| `warp-scribe-cli history [--json] [--limit N]` / `history search <text>` | Standalone history list/search, newest first, default limit 20 (`0` = all), Turkish-lenient search. |
| `warp-scribe-cli history clear [--yes]` | App-required; without `--yes` reports the exact entry count and exits 0; with `--yes` clears through the running app and prints `history cleared`. Unknown args/typos exit 2; missing app exits 1. |
| `warp-scribe-cli usage [--json]` | Standalone local usage totals this month (UTC) and all time; no network/key. |
| `warp-scribe-cli copy-last [--id <entry>]` | Standalone copy of the newest/selected history text to the Wayland clipboard (`wl-copy`). |
| `warp-scribe-cli paste-last [--id <entry>]` | App-required target/token-verified re-paste of the newest/selected history entry: one focus-token commit (`Pasted N characters.`) or one clipboard copy fallback (`Copied to clipboard instead: <reason>.`); never both, never the transcript printed, busy take refused. |
| `warp-scribe-cli media [status] [--json]` / `media resume` | Standalone passive MPRIS ticket view / release; works with the app stopped. |
| `warp-scribe-cli transcribe --file <wav> [--mode batch\|realtime] [--json] [--events] [--pace realtime\|none]` | Standalone file transcription with the selected engine (default realtime): Scribe cloud (paid network request) or local Whisper Medium (no key, no network); batch mode uses the Scribe batch options from settings; never opens the mic/app. |
| `warp-scribe-cli settings [--json]` / `settings get` / `settings set <key> <value> ...` | App-required full settings snapshot or validated atomic live edit; includes `engine`, `fallback_to_local`, `dictation_mode`, the Scribe batch keys, `language`/`whisper_language`, `overlay_collapse_secs` and `shortcut` (40 editable keys); `keyterms`/`secondary_languages` are comma-separated; mid-take only `keyterms`. Implemented in T34. |
| `warp-scribe-cli retry-last` | App-required one-shot retry of the newest failed WAV; follows the app's engine and retry-fallback logic; prints the safe controller summary, never the transcript; implemented in T34. |
| `warp-scribe-cli --version` / `--help` | Support line before any state / usage. |

Exit codes: `0` success, `1` command/state/verification failure, `2` usage
error. Full flags, output shapes, status JSON and doctor check ids are in
[docs/cli.md](docs/cli.md); see [Status and coverage](docs/parity.md) for the
current v0.1.42 status and the documented deliberate differences.

There is no CLI model-download command. The local model is downloaded only
from the Settings/onboarding model card, or placed manually at
`~/.warp/scribe/models/ggml-medium-q8_0.bin`; `doctor` reports its state.

## Configuration

`~/.warp/scribe/settings.json` is flat snake_case JSON with
`schema_version: 1`; a missing file means the defaults. Every field, default,
accepted range and effect is in [docs/configuration.md](docs/configuration.md).
Highlights: `engine` (`elevenlabs`/`whisper`), `fallback_to_local` (retry-only,
off by default), `dictation_mode` (`live` default/`batch`), the Scribe batch
options (`batch_no_verbatim` default true, `batch_numbers_format` default
`digits`, `batch_tag_audio_events` default false), `inject`
(`auto`/`live`/`deferred`/`clipboard`/`overlay`), `overlay_collapse_secs`
(default 8, range 2–120), `language` (ElevenLabs; `auto` or a code),
`whisper_language` (Whisper; `auto` or a code), the local performance
settings (`whisper_model`, `whisper_threads`, `whisper_beam`,
`whisper_adaptive_audio_ctx`, `whisper_device`), `commit`
(`turn_prediction`/`vad`/`manual`), `clipboard`, `show_popup`
(old `osd`), `tones`, `pause_media`, `history` and retention,
`start_at_login`, `close_to_tray`, `reduce_motion`, `max_session_secs`, and the
Scribe recognizer options. Unknown keys from a newer build survive a save; a
newer schema is left untouched; malformed JSON never crashes startup (the app
reports a warning and
  runs defaults). The key is never stored in settings. `keep_audio` and
  `key_file` do not exist in Warp Scribe; the key lives only in the environment
  or the private key store.

The Settings UI (T30–T31) is implemented with six sections: **General**
(start at login, close to tray, show popup, reduce motion, shared suite text
  size/palette, API-key presence and verify-current/verify-and-save flow, Open
  setup), **Dictation** (engine choice, then the **Dictation mode**
  segmented control Live/Batch; for `whisper` the model selector, model
  card with explicit Download, inference threads, final beam, adaptive
  encoder window, inference device and power tip; for `elevenlabs` live the Scribe live fields
  (model, commit, VAD, secondary languages, background filter, multilang
  mode, keepalive, reconnect context), and for cloud batch language, the
  three batch options, keyterms, fallback to local and max session with the
  live-only fields hidden; each engine has its own language row
  (`language` for ElevenLabs, `whisper_language` for Whisper) and `keyterms`
  applies to both; Scribe-only fields are hidden for local; local batch shows
  the model card, model selector, performance rows, Whisper language, keyterms
  and max session with a note that the Scribe batch options do not apply;
  inline validation and the provider fallback note),
  **Injection** (injection mode, live preedit and hold live in live mode,
  commit timeout, clipboard policy and paste settle with explicit T06 Option A
  inert labels/notes; batch or clipboard/overlay mode hides live preedit/hold
  live, clipboard mode explains the copy-only path, and overlay mode adds the
  collapse timeout plus Copy/New dictation/microphone behaviour),
  **History** (history enable,
  retention days/entries, Open
History and the Clear-history link to the History page's exact-count
  confirmation), **Feedback** (tones, pause media, held media players
  identity/mode and Resume media), and **Diagnostics** (Refresh diagnostics
  showing read-only doctor checks/hints). Edits apply live;
an invalid value is refused inline before anything is written; during a take
only keyterms is accepted (forwarded live) and every other change is visibly
refused with the running settings and file untouched. Shared text size/palette
remain kit state (nothing palette-related is stored in `settings.json`).
Changing `engine`, `fallback_to_local`, `dictation_mode` or the batch options
while idle applies to the next take.

A new key in Settings (cloud engine) is verified in memory with the free realtime handshake
(no audio upload) before `key::store` writes it `0600`; a rejected key leaves
the existing key untouched, an environment key is reported and used without
being copied, and the key value is never displayed after entry. The
`config` (standalone read-only) and `settings` (app-required `get`/`set`) CLI
commands are implemented (T33/T34) alongside the UI; editing `settings.json`
while the app is stopped remains supported.

## Privacy

**Audio leaves the device only on the ElevenLabs route; the local route never
sends dictation audio to the network.** With `engine = "elevenlabs"` (the
default), live audio leaves the machine over TLS to `api.elevenlabs.io`;
batch dictation, retries and `transcribe --file --mode batch` send the
recorded WAV over HTTPS to Scribe batch; `transcribe --file` in realtime mode
streams through the realtime endpoint. With `engine = "whisper"` or a retry-only local
fallback, the audio is transcribed by the in-process local Whisper model on
the CPU (or the Vulkan GPU when built with the optional feature) and is not uploaded. The only network use of the local route is the
explicit, user-initiated model download from Hugging Face (the settings and
onboarding model card); `doctor` never downloads it. `verify-key` and
`doctor --online` remain cloud key checks and perform a free realtime
handshake with no audio. There is no telemetry, analytics or update check.
Locally, Warp Scribe
stores settings, history (text/metadata only), the private WAV spool (failed
takes kept; successful/empty takes deleted; retry `<take>.txt` markers
are empty `0600` metadata only), the downloaded model under
`~/.warp/scribe/models/`, media ticket, generated cues, a 0600
plaintext API key, the onboarding completion marker, the loopback door
endpoint and the generated Hyprland snippet under
`~/.warp/scribe`; logs contain state/error sentences only. The key and
transcript are never printed by doctor/status errors; `status` intentionally
includes `last_transcript`. Clipboard behavior is text-only; in v0.1 the
T06 clipboard-only fallback leaves the transcript on the clipboard, and
`restore` is inert. Read the full details, file modes, trust boundaries and
deletion steps in [Privacy](docs/privacy.md).

## Troubleshooting

Run `warp-scribe-cli doctor` first; it is read-only, never starts the app and
prints a hint for every warning/failure. `doctor --online` checks the key
without uploading audio. Common failures (missing key, fcitx5/addon not
loaded, restart needed, focus token empty, clipboard-only fallback, missing
or invalid Whisper model / download failure / fallback not firing, missing
`pw-record`/`wl-copy`/`pw-play`, overlay/tray unavailable, failed-take retry,
  history warnings, autostart and Right Alt binding) and exact fixes are
in [Troubleshooting](docs/troubleshooting.md). Application logs are under
`~/.warp/logs`; the app never restarts fcitx5 or edits Hyprland config for you.

## Development

Requirements: the Rust channel in `rust-toolchain.toml`, GPUI Linux
development packages, Python 3.11+ (for `scripts/version.py`), CMake and fcitx5
5.1.x headers (for the addon/CTest), plus a C++ toolchain for the bundled
whisper.cpp build. The vendored `whisper-rs-sys` fork supplies checked-in
bindings, so neither LLVM/libclang nor `WHISPER_DONT_GENERATE_BINDINGS` is
needed. From the app root:

```sh
cargo build --locked --bins
cargo test --locked
cargo test --locked -p warp-scribe-core
cargo fmt --all --check
cargo fmt --all --manifest-path crates/warp-scribe-core/Cargo.toml --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets -p warp-scribe-core -- -D warnings
python3 scripts/version.py check
```

Addon build and tests:

```sh
cmake -S addon -B .build/addon -DCMAKE_BUILD_TYPE=Release
cmake --build .build/addon
ctest --test-dir .build/addon --output-on-failure
scripts/build-addon dist/warp-scribe-stage   # stage payload under a bundle root
```

Release packaging and local dry run (from a warp-suite checkout with
`warp-installer` built, e.g. `cargo build --release -p warp-installer`; the binary is
`.build/target/release/warp-installer`, on PATH as `warp-installer` below):

```sh
# package this app alone for the host platform; writes flat assets under
# ../warp-scribe/dist/ (Linux tarball or Windows ZIP).
# Add --allow-dirty for a dirty checkout.
warp-installer build --standalone --root ../warp-scribe

# the same from the suite checkout without `warp-installer` on PATH:
cargo run --quiet --manifest-path Cargo.toml -p warp-installer -- \
  build --standalone --root ../warp-scribe
```

In standalone mode the engine builds both bins with `--locked`, stamps the
version facts, calls `scripts/build-addon` for the Linux addon payload, stages
the Windows extras (icon and portable README) and writes the host platform's
archive under the app's `dist/`; a missing declared hook or extra asset fails
the build. The reusable `app-release.yml` workflow runs the same standalone
build on Linux and Windows, writes one `SHA256SUMS` over exactly the attached
files and publishes unless it is a dry run.

`.github/workflows/ci.yml` calls the reusable `app-ci.yml` workflow for the
shared Linux/Windows Rust gate (version consistency, fmt, clippy, app and
`warp-scribe-core` tests, locked bin build) and keeps the Linux-only fcitx5
addon job inline. `.github/workflows/release.yml` is a thin caller of the
reusable `app-release.yml` workflow: `push` of tag `v<version>` and manual
`workflow_dispatch` remain local triggers. The workflow validates the tag
against `version.toml` (a dispatch on a non-tag ref skips that check only for a
dry run), runs the gate on both platforms, builds and packages with the engine
and writes one `SHA256SUMS` covering the attached Linux tarball and Windows
ZIP. The safe `workflow_dispatch` input `dry_run` (default `true`) runs both
platform builds, uploads their artifacts plus the combined `SHA256SUMS` and
creates no release; publishing from a dispatch requires
`dry_run=false` on a `v<version>` tag ref, and a tag push publishes. The
v0.1.42 Linux release was published from tag `v0.1.42` under the owner's
T39/T40 approval; no Windows tag or asset has been published.

Suite integration (from a warp-suite checkout): `warp-installer setup` clones and
links the apps, `warp-installer sync` fast-forwards them, `warp-installer build --app
warp-scribe` builds and packages through the engine, and `warp-installer build
--standalone --root ../warp-scribe` packages the release artifacts; the
combined bundle's `bundle-install.sh` / `install.cmd` shims call `warp-installer`'s
`install --bundle` and `uninstall --bundle` (record in
`~/.warp/bundle-install.json`), and `warp-installer update --channel <channel>`
consumes the team channel. The Linux fcitx5 addon hook is not run on Windows.

The app's `app.toml` declares `display_name = "Warp Scribe"`,
`gui_bin = "warp-scribe"`, `linux_extra_build = "scripts/build-addon"`,
`windows_extra = ["packaging/windows/warp-scribe.ico",
"packaging/windows/README.txt"]`, `icon_prefix = "warpscribe"`,
`scalable_svg = ...`; it is Windows-capable and no longer sets `windows_skip`.

Tests never call the live API, the microphone, the user's fcitx5, the
compositor or real media players, and local-engine tests never download the
real Whisper model or call the network: they use a test `ModelPin` with a
local HTTP server for download tests and a scripted local engine behind the
provider seam. They use fake executables on `PATH`, local
WebSocket/HTTP servers, a peer-to-peer D-Bus fake, scratch `HOME`/XDG roots and
headless GPUI probes. Real-model download/inference is an explicit manual
check. The opt-in live smoke test is ignored by default and
needs `WARP_SCRIBE_LIVE_SMOKE=1` plus a real key; it uploads no audio. Owner-
assisted live checks are recorded with their task card, not asserted by CI.
See [AGENTS.md](AGENTS.md) for the module/architecture rules and the suite
packaging contract.

### Repository layout

| Path | Purpose |
|---|---|
| `src/main.rs`, `src/lib.rs` | GPUI app bootstrap and probe-boundary library |
| `src/{host,core_link,core_host,tray,tray_icon,overlay,hud,theme,assets,logging}.rs` | App-level host, core/session wiring, tray, overlay, theme and logging |
| `src/panel.rs` | `PanelServices` seam (key verification, diagnostics, addon setup, installed CLI path, local model status/explicit download); production wired in `main`, fakes in probes |
| `src/ui/` | Main window shell, About, History view (`history.rs`: list/search/detail/copy/paste/delete/two-step clear/usage), six Settings panes (`settings.rs`), first-run onboarding (`onboarding.rs`), widgets |
| `src/bin/warp-scribe-cli.rs` | Console client and CLI commands |
| `crates/warp-scribe-core/` | Headless core: settings, key, paths, audio, spool, provider (`provider/`), local Whisper engine (`whisper/`), session, inject, fcitx/addon install, control/door/instance, history/usage, recovery, media, notify, tones, autostart, snippet, onboarding, transcribe, doctor |
| `addon/` | C++ fcitx5 addon (`warp_scribe_commit`), CMake and CTest/D-Bus tests |
| `packaging/linux/`, `packaging/windows/` | Desktop entry, `warpscribe` hicolor icons + SVG; Windows `.ico` and portable `README.txt` |
| `scripts/` | `version.py`, `build-addon` hook (Linux; stages the fcitx5 payload under a bundle root) |
| `build.rs`, `app.toml`, `assets/`, `src/assets.rs` | Windows resource embedding; suite build facts (`display_name`, `gui_bin`, `linux_extra_build`, `windows_extra`, icon prefix; no `windows_skip`); app-local `EmbedAssets` loads embedded app/tray icons and family marks first, with `gpui-kit` `AllAssets` as the fallback so the CLI stays GPUI-free |
| `examples/hyprland/` | Native Right Alt snippet seed and its stub test |
| `docs/` | Configuration, CLI, privacy, troubleshooting, parity/status and ADRs |
| `tests/` | Headless probes for CLI, host/lifecycle, surfaces, history (4), settings (8), onboarding (6), panel support fakes, version, doctor |

## Licence and notices

Warp Scribe, its addon and its new scaffolding are **MIT**. The shared
`warpui-kit-*` crates and the old `omarchy-scribe` are MIT; portions of the
behaviour and code derived from `omarchy-scribe` retain its copyright and
permission notice in [LICENSE](LICENSE) and [NOTICE](NOTICE). The local Whisper
engine compiles whisper.cpp/ggml (MIT, Copyright (c) 2023-2024 The ggml
authors) through whisper-rs (Unlicense); their attribution and the
whisper.cpp MIT notice are in [NOTICE](NOTICE). The addon carries
the same notices in `addon/LICENSE` and `addon/NOTICE`, and the release payload
carries them under `share/warp-scribe/`. Existing GPL-3.0 suite apps are read
for patterns only: no GPL code, assets or generated docs are copied here. New
version script, hooks, workflows, addon source and docs are written fresh for
Warp Scribe unless explicitly ported from the MIT old app with its notice
preserved.

If you distribute or modify Warp Scribe, keep [LICENSE](LICENSE) and
[NOTICE](NOTICE) with the source and any bundle payload (including
`share/warp-scribe/LICENSE` and `NOTICE`).
