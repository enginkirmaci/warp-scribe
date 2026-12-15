# Warp Scribe

Live dictation at the cursor for Linux, built on ElevenLabs Scribe.

Warp Scribe is a tray-first desktop app: hold or toggle dictation, speak, and
watch words land at the cursor in the focused app while an overlay shows the
live transcript. It is the Linux-first member of the MIT side of the warp
suite, meant as a full parity replacement for the old MIT `omarchy-scribe`
app while leaving the old app installed and untouched.

**Status:** v0.1 Linux parity work is in its final phase (T22–T34 landing).
Windows is **not** supported in v0.1; a Windows slice is planned after the
Linux release (T41–T45). See [Status and coverage](docs/parity.md) for exactly
what is verified in the current checkout, what is still landing, and the code
gaps found while writing these docs.

**Docs:** [Configuration](docs/configuration.md) ·
[CLI reference](docs/cli.md) · [Privacy](docs/privacy.md) ·
[Troubleshooting](docs/troubleshooting.md) · [Status & coverage](docs/parity.md) ·
[Addon](addon/README.md) · [Hyprland snippet](examples/hyprland/README.md) ·
[ADRs](docs/adr/0001-fcitx5-addon-load.md) · [AGENTS](AGENTS.md)

## What it does

- **Live dictation through a focus-token fcitx5 addon.** Warp Scribe speaks to
  its own addon over the session bus; every preedit and commit is checked
  against a focus token captured when the take starts, so a focus move never
  retargets text into another window.
- **Tray-first lifecycle.** The app keeps running in the StatusNotifier tray
  when the main window closes (`close_to_tray = true`), starts at login by
  default (`start_at_login = true`, with `--background`), forwards a second
  launch to the existing instance, and quits only through the explicit quit
  path. There is no background daemon binary: the GUI owns the core, and
  `warp-scribe-cli` is its console client.
- **A non-focusing overlay.** A Wayland layer-shell card (`KeyboardInteractivity
  ::None`, pointer-transparent, never activated) shows preparing, listening
  with live partial text and 13-band levels, transcribing, done/copied,
  no-speech and error states. `show_popup = false` turns it off; `reduce_motion`
  disables animation. A compositor without layer-shell gets no overlay rather
  than a focus-stealing fallback.
- **Full recognizer controls.** Scribe Realtime with model fallback, commit
  strategies, VAD threshold, keyterms, secondary languages, background
  filtering, multilingual mode, keepalive and reconnect context (see
  [Configuration](docs/configuration.md#recognizer-options)).
- **Safe fallback under T06 Option A.** The owner approved clipboard-only for
  no-input-context and focus-loss cases in v0.1: Warp Scribe records, copies
  the text once with `wl-copy`, and reports `copied`; it never sends a synthetic
  paste chord. The guarded paste prototype stays compiled behind a disabled
  seam and is never called.
- **Nothing lost.** Every take is spooled to a private WAV while recording.
  Successful and empty takes delete their WAV; failed takes keep it for
  `retry-last` (Scribe batch), with 7-day/200 MB pruning that always keeps the
  newest failed take. Recovered transcripts enter history/usage once with
  source `retry-last`.
- **History, search, usage and re-paste.** Local text + metadata only (never
  audio paths), newest-first Turkish-lenient search, retention, copy/paste and
  clear actions, plus local usage totals. The History pane and re-paste
  hand-off are landing with T25; the core and storage are implemented.
- **Quiet while dictating.** Playing MPRIS players are paused (or muted when
  they cannot pause) before the microphone opens, recorded in a crash-safe
  `0600` ticket, released after the take, and recoverable after a crash or
  from the tray's Resume media action. Device/sink volume is never touched.
  Missing players or a failure never fails dictation.
- **Feedback you can turn off.** Start/stop/error cues are generated and cached
  privately; failures raise at most one desktop notification with a Retry
  action (or a plain bounded fallback) that never contains a transcript, key
  or window title. Tones, popup, media pause and notification behavior are
  controlled by settings.
- **Diagnostics without a running app.** `warp-scribe-cli doctor [--json]
  [--online]` explains common failures with stable check ids and hints;
  `verify-key` proves the key with a free realtime handshake that uploads no
  audio. Neither starts the app, touches the microphone or prints the key.
- **Migration from the old app.** First use imports compatible settings and
  the API key from `omarchy-scribe` read-only, reports every key's outcome, and
  never imports old history or old audio. The old tree, addon and service are
  never modified or removed.

## Linux-only status

- Supported target for v0.1: Linux with a Wayland desktop and fcitx5 5.1.x.
  The provided Right Alt snippet and overlay target a Hyprland session with
  wlroots layer-shell and foreign-toplevel support; the tray needs a
  StatusNotifierItem host; media pause uses generic MPRIS.
- There is **no Windows release or installer** in this version. The package
  carries a Windows `.ico`/resource build hook and the suite's Windows build
  skips Warp Scribe via `windows_skip = true`; the Windows slice is T41–T45.
- The app never edits `~/.config/hypr/*`, never restarts fcitx5 on its own and
  never writes root-owned fcitx5 directories. The Right Alt snippet is generated
  for the owner to load; addon installation defaults to the user-local route.
- `omarchy-scribe` is read-only from Warp Scribe's point of view: its files,
  addon (`/scribe`, `scribe_commit`) and service are left untouched and the two
  can coexist.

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
  the reserved restore path), and `notify-send` for failure notifications
  (optional).
- A StatusNotifierItem host for the tray (for example the Omarchy/Quickshell
  shell); without one the app keeps running without a tray.
- An ElevenLabs account and API key. Audio is sent to ElevenLabs Scribe; see
  [Privacy](docs/privacy.md).
- To build from source: the Rust channel pinned in `rust-toolchain.toml`
  (currently 1.99) and, for the addon, CMake plus fcitx5 5.1.x development
  headers (for example `cmake g++ fcitx5-modules-dev libfcitx5core-dev
  libfcitx5utils-dev libfcitx5config-dev` on Ubuntu 24.04; fcitx5 5.1.24 is
  verified locally). The GPUI Linux dependencies are Wayland/xkbcommon/XCB,
  Vulkan and Fontconfig headers.

## Install

The suite owns the per-user installer; the app repository owns its own release
tarball. Both use the same bundle layout:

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

### Through warp-suite (recommended)

From a warp-suite checkout with the sibling app linked:

```sh
scripts/build/build.sh --app warp-scribe     # release build + bundle in dist/linux/
scripts/deploy/deploy.sh --local             # build, then install per-user
# or install an already extracted/release bundle:
scripts/deploy/deploy.sh --bundle <path-to-bundle-or-tar.gz>
```

The installer copies both binaries to `~/.local/bin`, the desktop entry to
`~/.local/share/applications` (resolving `__WARP_SUITE_BIN__`), icons to
`~/.local/share/icons/hicolor`, and the `share/warp-scribe/` payload to
`~/.local/share/warp-scribe/` (including its `LICENSE`/`NOTICE`). It records
every installed path. No root is needed and no system fcitx5 directory is
written. Uninstall removes exactly the recorded files and leaves `~/.warp`
data alone:

```sh
# from the extracted bundle:
bash bundle-install.sh --uninstall
# or from warp-suite:
scripts/deploy/deploy.sh --uninstall
# the install record is ~/.local/share/warp-suite/installed.txt
```

The build hook `scripts/build-addon <bundle-root>` builds the fcitx5 addon
through CMake using the installed fcitx5 5.1.x headers and stages the payload
above; the app release workflow and suite build call the same hook. See
[Addon README](addon/README.md).

### From the app release tarball

The app's release workflow (tag `v<version>` matching `version.toml`) produces
`warp-scribe-<version>-linux.tar.gz` and `SHA256SUMS` with both binaries, the
desktop entry, icons, addon payload and `LICENSE`/`NOTICE`. There is no Windows
asset and no app-owned installer script:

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

### First run, key and onboarding

First-run onboarding (T32) is landing; when it lands it will guide the
privacy/cost disclosure, key entry/verification or imported key, the import
report, addon status/install, the generated Hyprland snippet and the autostart
default. The underlying commands work now:

- Put the key in `$ELEVENLABS_API_KEY` or save it at
  `~/.warp/scribe/api-key` with mode `0600` (the app reads the environment
  first). The old app's key file is an import source only. See
  [Configuration](docs/configuration.md#key-precedence-and-storage).
- Check it with `warp-scribe-cli verify-key` (free realtime handshake, no
  audio) or `warp-scribe-cli doctor --online`.
- The one-time importer runs on the first start when old data exists and
  writes `~/.warp/scribe/import-omarchy-scribe.json`; see
  [Migration](#migration).
- `start_at_login` defaults to true, so launching the app creates the user
  autostart entry with `--background`. Closing the main window leaves the app
  in the tray by default.
- `warp-scribe-cli addon install` installs the user-local addon payload, the
  `.conf` fcitx5 reads and the user systemd drop-in for the discovered fcitx5
  unit. It never restarts fcitx5; `addon status` tells you when a restart is
  needed and prints manual fallback steps if no user systemd route is
  available. `addon uninstall` removes only owned files and the managed
  drop-in, and `addon install --dry-run` shows the plan without writing.

### Right Alt binding

The app generates a standalone native Hyprland Lua snippet at
`~/.warp/scribe/hyprland/warp-scribe.lua` (onboarding T32; the seed is
[`examples/hyprland/warp-scribe.lua`](examples/hyprland/warp-scribe.lua)). It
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
[examples/hyprland/README.md](examples/hyprland/README.md). Current onboarding
status: the generator (`snippet.rs`) and doctor check exist, but the UI button
that writes and explains the snippet is T32 (landing); doctor's hint prints the
load line, and the seed can be copied into place with the installed CLI path
until then.

## Dictation, focus safety and recovery

### Injection modes

| Setting | With a focused fcitx5 context | Without one / live lost |
|---|---|---|
| `auto` (default) | Live preedit and commits through the token. | Record; at stop insert once through the token if the same target still has a fresh token, otherwise copy once (clipboard-only). |
| `live` | Live only. | Never paste; copy the transcript/remainder once and report the state. |
| `deferred` | Record and insert once at stop through the token if still current, else copy. | Same. |

`hold_live = false` makes the Right Alt `start`/`stop` pair deferred in `auto`
(and `live_disabled` in `live`); `toggle` stays live-capable. `live_preedit`
controls the underlined partial. The T06 Option A safety decision means v0.1
never sends a synthetic Ctrl+V/Ctrl+Shift+V: no-context and focus-loss cases
copy the text and say so. `status --json` reports `last_outcome` (`committed`,
`copied`, `nothing`), and the overlay/tray/main window show `Copied`/`copied`
honestly. `clipboard = "restore"` and `paste_settle_ms` are inert until an
approved paste route exists.

The fcitx5 addon is `warp_scribe_commit` / `libwarp_scribe_commit.so`, object
`/warp_scribe`, interface `io.github.enginkirmaci.WarpScribe1`; see
[ADR 0002](docs/adr/0002-focus-token.md). The old `/scribe` addon coexists and
is never touched.

### Failed takes and retry

A failed take keeps its WAV under `~/.warp/scribe/recordings/`; a successful or
empty take deletes its WAV. Nothing retries automatically: the tray's Retry
failed take action (or the notification Retry action, or planned
`warp-scribe-cli retry-last`) batch-transcribes the newest failed WAV once,
writes a private `<take>.txt` marker, delivers once (in v0.1 the T06 route
copies it to the clipboard), records the recovered text in history/usage once
with source `retry-last`, and deletes the WAV on success. Markers are `0600`
and never pruned; a second retry of the same take is a quiet no-op. Pruning
keeps 7 days / 200 MB and always keeps the newest failed take. The CLI
`retry-last` exposure is landing with T26/T33; see [CLI reference](docs/cli.md).

### History, search and re-paste

`~/.warp/scribe/history.json` stores text + metadata only (id, start/end
timestamps, model, language, text, duration and optional outcome/error/source);
audio paths never enter it. It is `0600`, written atomically, defaults to 30
days / 1,000 entries, supports newest-first Turkish-lenient search (`İ`, `I`,
`ı`, `i` compare as `i`), clear, and local usage totals for this month (UTC)
and all time. A corrupt or unknown-version file is copied to
`history.json.bak` and a fresh history starts; `history = false` stops new
writes without deleting the file. The History pane, search/clear/copy/paste
re-paste hand-off are landing with T25; core history/usage and the host history
handle are implemented. Re-paste must hide the Warp Scribe window, confirm the
previous external target and insert once, or copy if it cannot confirm; it
never pastes into a Warp Scribe window or pastes twice.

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
  `~/.warp/scribe/cues/` (48 kHz mono 16-bit WAV, `0600`). Missing `pw-play`
  warns once and never aborts dictation.
- A failed take raises at most one desktop notification with a Retry action
  when the notification server supports actions (plain bounded fallback
  otherwise). Bodies are bounded, whitespace-collapsed error sentences — never
  a transcript, key, track title or window title. Notifications still appear
  when `show_popup`/`tones` are off. No Omarchy shell helper is used.

## CLI quick reference

Two binaries: `warp-scribe` (GUI/core/tray/overlay) and `warp-scribe-cli`
(console client, links core directly, no GPUI). Current CLI commands:

| Command | Purpose |
|---|---|
| `warp-scribe-cli start` / `stop` / `toggle` / `quit` | Lifecycle against the **running** app; never auto-launch. |
| `warp-scribe-cli status [--json]` | Phase, elapsed, model, live capability/fallback, last error/transcript, spool, last outcome, retry available, held players. |
| `warp-scribe-cli addon status [--json]` | Read-only addon install/loader/loaded state, route, restart-needed, manual steps. |
| `warp-scribe-cli addon install [--dry-run] [--json]` | Install user-owned payload, `.conf` and discovered systemd drop-in; idempotent; never restarts fcitx5. |
| `warp-scribe-cli addon uninstall [--json]` | Remove owned addon files and managed drop-in only. |
| `warp-scribe-cli doctor [--json] [--online]` | Read-only checks with stable ids/hints; any fail exits 1; `--online` verifies the key without audio. |
| `warp-scribe-cli verify-key` | Realtime handshake; prints `valid` or the reason; no audio upload; exit 0 only when valid. |
| `warp-scribe-cli --version` / `--help` | Support line before any state / usage. |

Exit codes: `0` success, `1` command/state/verification failure, `2` usage
error. The remaining planned commands — `config`, `history`, `usage`,
`copy-last`, `paste-last`, `media`, `retry-last`, `settings`, `transcribe` —
are landing with T26/T33/T34 and are marked as planned in
[CLI reference](docs/cli.md) until their tests land. Full flags, status JSON
shape, doctor check ids and planned contracts are in
[docs/cli.md](docs/cli.md).

## Configuration

`~/.warp/scribe/settings.json` is flat snake_case JSON with
`schema_version: 1`; a missing file means the defaults. Every field, default,
accepted range and effect is in [docs/configuration.md](docs/configuration.md).
Highlights: `inject` (`auto`/`live`/`deferred`), `language` (`auto` or a code),
`commit` (`turn_prediction`/`vad`/`manual`), `clipboard`, `show_popup` (old
`osd`), `tones`, `pause_media`, `history` and retention, `start_at_login`,
`close_to_tray`, `reduce_motion`, `max_session_secs`, and the Scribe recognizer
options. Unknown keys from a newer build survive a save; a newer schema is left
untouched; malformed JSON never crashes startup (the app reports a warning and
runs defaults). The key is never stored in settings. `keep_audio` and
`key_file` do not exist in Warp Scribe; the old key file is imported into the
new private key store.

The settings UI (T30/T31), `settings`/`config` CLI (T33/T34) and onboarding
(T32) are landing; until they are present, edit `settings.json` while the app
is stopped or use the core's validated settings command through the running
app.

## Migration from `omarchy-scribe`

On the first start with old data present, the importer runs before settings
load, reading only:

- `~/.config/omarchy-scribe/config.toml` (old TOML; `osd` → `show_popup`,
  direct keys mapped 1:1, `keep_audio` and `key_file` skipped and reported);
- old key sources (`~/.config/omarchy-scribe/api-key`,
  `~/.config/elevenlabs/api-key` or an explicit old `key_file`) only to copy a
  usable key into `~/.warp/scribe/api-key` (`0600`) when the environment does
  not provide one;
- the old language file for `language = "auto"` resolution when available.

It **never imports old history or old audio**, never writes/moves/removes the
old tree, and records every key's outcome in
`~/.warp/scribe/import-omarchy-scribe.json`. A malformed old config imports
nothing and records the parser error (line/column/message, not values); a
failed/malformed report is retried on the next start once fixed. If new Warp
Scribe settings already exist, the importer reports `needs_confirmation` and
writes nothing until explicitly confirmed (the confirmation UI is T32). The old
app, its addon (`/scribe`, `scribe_commit`) and its service stay installed and
untouched. Old history/audio remain where they were; remove them yourself only
if you no longer use the old app.

## Privacy

Audio is transcribed by ElevenLabs Scribe, not locally: live audio leaves the
machine over TLS to `api.elevenlabs.io`; retries send the failed WAV over HTTPS
to Scribe batch; `verify-key`/`doctor --online` perform a free realtime
handshake with no audio. There is no telemetry, analytics or update check.
Locally, Warp Scribe stores settings, history (text/metadata only), the private
WAV spool (failed takes kept; successful/empty live takes deleted; retry
markers aware), media ticket, generated cues, a 0600 plaintext API key, the
loopback door endpoint and the generated Hyprland snippet under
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
`pw-record`/`wl-copy`/`pw-play`, overlay/tray unavailable, failed-take retry,
history/import warnings, autostart and Right Alt binding) and exact fixes are
in [Troubleshooting](docs/troubleshooting.md). Application logs are under
`~/.warp/logs`; the app never restarts fcitx5 or edits Hyprland config for you.

## Development

Requirements: the Rust channel in `rust-toolchain.toml`, GPUI Linux
development packages, Python 3.11+ (for `scripts/version.py`), CMake and fcitx5
5.1.x headers (for the addon/CTest). From the app root:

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

Release staging and local dry run:

```sh
scripts/stage-release
# builds both bins with --locked, stages the bundle, calls scripts/build-addon,
# writes dist/warp-scribe-<version>-linux.tar.gz and dist/SHA256SUMS
(cd dist && sha256sum -c SHA256SUMS)
```

Suite integration (from a warp-suite checkout): `scripts/build/build.sh --app
warp-scribe` stages every bin target, the share payload and the addon hook
output; `scripts/deploy/deploy.sh --local` installs per-user; `bundle-install.sh
--uninstall` / `deploy.sh --uninstall` removes recorded paths while preserving
`~/.warp`. The app release workflow runs the same Rust gate as `.github/workflows/ci.yml`
plus `scripts/stage-release`, checks the pushed tag against `version.toml`, and
publishes the tarball + `SHA256SUMS`; there is no Windows job.

The app's `app.toml` declares `gui_bin = "warp-scribe"`,
`linux_extra_build = "scripts/build-addon"`, `icon_prefix = "warpscribe"`,
`scalable_svg = ...` and `windows_skip = true` (Linux-only until T41–T45).

Tests never call the live API, the microphone, the user's fcitx5, the
compositor or real media players. They use fake executables on `PATH`, local
WebSocket/HTTP servers, a peer-to-peer D-Bus fake, scratch `HOME`/XDG roots and
headless GPUI probes. The opt-in live smoke test is ignored by default and
needs `WARP_SCRIBE_LIVE_SMOKE=1` plus a real key; it uploads no audio. Owner-
assisted live checks are recorded with their task card, not asserted by CI.
See [AGENTS.md](AGENTS.md) for the module/architecture rules and the suite
packaging contract.

### Repository layout

| Path | Purpose |
|---|---|
| `src/main.rs`, `src/lib.rs` | GPUI app bootstrap and probe-boundary library |
| `src/{host,core_link,core_host,tray,tray_icon,overlay,hud,theme,assets,logging}.rs` | App-level host, core/session wiring, tray, overlay, theme and logging |
| `src/ui/` | Main window, About, History/Settings panes (landing) |
| `src/bin/warp-scribe-cli.rs` | Console client and CLI commands |
| `crates/warp-scribe-core/` | Headless core: settings, key, import, paths, audio, spool, provider, session, inject, fcitx/addon install, control/door/instance, history/usage, recovery, media, notify, tones, autostart, snippet, doctor |
| `addon/` | C++ fcitx5 addon (`warp_scribe_commit`), CMake and CTest/D-Bus tests |
| `packaging/linux/`, `packaging/windows/` | Desktop entry, `warpscribe` hicolor icons + SVG, Windows `.ico` |
| `scripts/` | `version.py`, `build-addon` hook, `stage-release` |
| `build.rs`, `app.toml`, `assets/` | Windows resource embedding; suite build facts (`gui_bin`, `linux_extra_build`, `windows_skip`, icon prefix); embedded app/tray icons and family marks |
| `examples/hyprland/` | Native Right Alt snippet seed and its stub test |
| `docs/` | Configuration, CLI, privacy, troubleshooting, parity/status and ADRs |
| `tests/` | Headless probes for CLI, host/lifecycle, surfaces, version, doctor |

## Licence and notices

Warp Scribe, its addon and its new scaffolding are **MIT**. The shared
`warpui-kit-*` crates and the old `omarchy-scribe` are MIT; portions of the
behaviour and code derived from `omarchy-scribe` retain its copyright and
permission notice in [LICENSE](LICENSE) and [NOTICE](NOTICE). The addon carries
the same notices in `addon/LICENSE` and `addon/NOTICE`, and the release payload
carries them under `share/warp-scribe/`. Existing GPL-3.0 suite apps are read
for patterns only: no GPL code, assets or generated docs are copied here. New
version script, hooks, workflows, addon source and docs are written fresh for
Warp Scribe unless explicitly ported from the MIT old app with its notice
preserved.

If you distribute or modify Warp Scribe, keep [LICENSE](LICENSE) and
[NOTICE](NOTICE) with the source and any bundle payload (including
`share/warp-scribe/LICENSE` and `NOTICE`).
