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
  outside `host.update` with `cx.defer`, and poll on the timer pump (this GPUI
  does not service cross-thread wakeups on foreground tasks). Never construct
  a second session/controller in the host.
- Data lives under `~/.warp/scribe` (resolved from `HOME`, not XDG) and logs
  under `~/.warp/logs`; summary in [docs/privacy.md](docs/privacy.md). History
  stores text + metadata only — never audio paths. Successful/empty live takes
  delete their WAV; failed takes stay in the private `recordings/` spool for
  retry. The retry path writes an **empty** `0600` `<take>.txt` metadata-only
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
  (`osd` → `show_popup`).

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
  code.** The Right Alt snippet is standalone native Hyprland Lua, generated
  under `~/.warp/scribe/hyprland/warp-scribe.lua` with the installed CLI path
  (seed: [examples/hyprland/warp-scribe.lua](examples/hyprland/README.md)).
  The app never edits `~/.config/hypr/*` and never reloads Hyprland; the owner
  adds the one load line at the end of `hyprland.lua`. The snippet unbinds the
  stock `ALT + Alt_R` pair, handles US/AltGr/mixed leading layouts and a reload
  mid-hold. `Alt + Space` is not installed by default; the CLI `toggle` is for
  a user-chosen binding. No app code may use Hyprland IPC for target tracking;
  the guarded wlroots protocols (if used) and fcitx5 focus token are the only
  input mechanisms, and the overlay must never take keyboard focus.
- Overlay details: layer-shell `KeyboardInteractivity::None`, `focus: false`,
  transparent, bottom-centre, input region cleared, no `cx.activate`; a missing
  layer-shell capability means no overlay (never a focusable fallback), and
  pointer pass-through/multi-monitor remain owner-assisted checks where
  recorded. Open the overlay with raw `cx.open_window`, **not**
  `gpui_kit::open_window`: the kit opener wraps the view in `base::Root`, whose
  component `WindowState` paints an opaque window background and border that
  show as a rectangular plate around the rounded card on a layer surface. Tray
  (ksni) runs on its own thread; GPUI never touches D-Bus. Listening layout:
  keep the 520×124 window / 480×92 card footprint; the live partial is the main
  read, using `font_list_title()` with a 1.2 line height and a 2-line clamp, and
  the 13 bands sit in the heading row so two lines still fit. The 5-second
  overlay watchdog (`host::OVERLAY_WATCHDOG`) hides an active card after five
  seconds without a fresh core report (phase/status change, partial, level,
  outcome or session heartbeat) while keeping the phase; a fresh report
  restores it. Recording sessions heartbeat every two seconds, so a quiet take
  stays visible; keep that heartbeat wired to `CoreUpdate::Heartbeat`.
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
  opens it; Finish requires key + addon loaded/restart-needed + generated
  snippet and writes the marker; Skip never writes it and leaves the Continue
  setup route; it never blocks tray/quit and can be reopened from Settings →
  General → Open setup) are implemented. T39 acceptance and the T40 app
  release/suite pin are recorded; no old-app import/migration ships.
- **Settings/onboarding side effects go through `src/panel.rs`'s
  `PanelServices` seam** off the GPUI foreground thread (background executor +
  timer poll): key verification via the free realtime handshake (no audio),
  offline doctor checks, read-only addon status/install and the installed CLI
  path. Production wires `ProductionServices` in `main`; headless probes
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
- Settings edits validate the whole document before writing; idle changes
  apply live without restart; during a take only `keyterms` is accepted and
  forwarded live, every other key is refused without touching the running
  config or file. The key is `ELEVENLABS_API_KEY` then
  `~/.warp/scribe/api-key` (`0600`, `Debug` redacted). Never log or print a
  key/transcript; `status` intentionally exposes `last_transcript`, and logs
  carry state/error sentences only.
- There is **no old-app import or migration**. The T11 importer and the
  onboarding/diagnostics import-report surfaces were removed by owner direction
  on 2026-12-16; the core, UI and CLI must not read `~/.config/omarchy-scribe`,
  its key files, its history or its language file. Warp Scribe starts with its
  own settings, key and history only.

## Suite packaging and release

- `app.toml` is lead-owned build metadata: `package = "warp-scribe"`,
  `gui_bin = "warp-scribe"`, `icon_prefix = "warpscribe"`,
  `scalable_svg = "packaging/linux/icons/warpscribe.svg"`,
  `linux_extra_build = "scripts/build-addon"`. It is Windows-capable and does not
  set `windows_skip` (the suite Windows build stages both exes). Do not edit
  `app.toml`, `Cargo.toml`, `Cargo.lock`, kit pins or `suite.toml` without
  ownership; report requested key changes to the lead.
- The suite's Linux build stages every bin target of the package, the app's
  `share/` payload, the hook output and uses `gui_bin` in the desktop entry's
  `Exec=`; `share/<path>` installs to `~/.local/share/<path>`. The hook
  `scripts/build-addon <bundle-root>` stages
  `share/warp-scribe/fcitx5/{libwarp_scribe_commit.so,warp_scribe_commit.conf}`
  plus `share/warp-scribe/{LICENSE,NOTICE}`; it is called by both the app
  release and the suite build (never a divergent second addon build). The hook
  needs CMake and fcitx5 5.1.x headers; a missing/failing hook fails the build
  with its diagnostic, and nothing in the build installs system-wide.
- Release staging: `scripts/stage-release` is the Linux path (also used by
  `.github/workflows/release.yml`): tag `v<version>` must match `version.toml`,
  runs the same Rust gate as `ci.yml`, builds both bins with `--locked`, stages
  the bundle via the hook, writes the tar.gz and `SHA256SUMS`.
  `scripts/stage-release.ps1` is the Windows PowerShell 5.1+ path: it stamps
  `WARP_SUITE_*` facts from `scripts/version.py`, runs
  `cargo build --release --locked --bins`, stages every bin target plus
  `LICENSE`, `NOTICE`, `warp-scribe.ico` and `packaging/windows/README.txt` in
  `dist/warp-scribe-<version>-windows-x64/`, writes
  `warp-scribe-<version>-windows-x64.zip` and ASCII/LF `SHA256SUMS` covering the
  attached files, and verifies the archive entries and hashes. Inno Setup
  (`iscc`) is optional: when it is on PATH the script compiles
  `warp-scribe-<version>-setup-x64.exe` from `packaging/windows/warp-scribe.iss`
  (per-user `%LOCALAPPDATA%\Programs\Warp Scribe`, Start Menu shortcut, no
  admin); `-NoInstaller` skips it and a missing `iscc` still yields a complete
  portable ZIP. `-BinDir <dir>` is the packaging-only smoke path with
  `warp-scribe.exe`/`warp-scribe-cli.exe` pre-staged instead of a cargo build.
  Do not add a settings seed: the app owns `%USERPROFILE%\.warp\scribe` and
  writes its defaults on first run.
- `.github/workflows/ci.yml` keeps its original Linux Rust gate and fcitx5 addon
  jobs and adds a `windows-latest` Rust gate (version consistency, fmt, clippy,
  app/core tests, locked build of both bins). `release.yml` keeps the Linux job
  and adds a Windows job running the same gate and `scripts/stage-release.ps1`.
  The combined `release` job needs both, writes one `SHA256SUMS` over the exact
  attached Linux tarball, Windows ZIP (and installer when built) and publishes.
  The workflow has a safe `workflow_dispatch` input `dry_run` (default `true`):
  a dry-run dispatch runs both gates/builds/staging and uploads each platform's
  artifacts without creating a release; publishing requires a tag push or
  `dry_run=false` on a `v<version>` tag ref. The v0.1.42 tag was published
  under the owner's T39/T40 approval and has no Windows asset. A later public
  tag/release/pin, including the first Windows-capable one, still needs
  explicit owner approval (T45); a local dry run plus checksum verification is
  the safe local check.
- Packaging assets: `packaging/linux/warp-scribe.desktop` keeps
  `Exec=__WARP_SUITE_BIN__/warp-scribe`, `Icon=warpscribe`,
  `StartupWMClass=warp-scribe`; icons are `packaging/linux/icons/warpscribe-*.png`
  and the scalable SVG. `packaging/windows/warp-scribe.ico` is referenced by
  `build.rs`; `packaging/windows/warp-scribe.iss` is the optional per-user Inno
  Setup script and `packaging/windows/README.txt` is the portable ZIP's usage
  and unsigned-build note. The Windows slice is implemented in this repository
  (native Windows backends, `warp-scribe.exe` GUI and `warp-scribe-cli.exe`
  console), with no published Windows release yet; T45 gates the first Windows
  tag. The icon/UX assets are T08's Studio Mic; never reuse the old app's icon.
- The suite assembler merges every app's `share/` subtree; the per-user
  installer installs all bins, desktop entry, icons and `share/warp-scribe/`
  payload to `~/.local/share/warp-scribe/`, records every path, and its
  `--uninstall` (and `deploy.sh --uninstall`) removes exactly recorded files;
  `~/.warp` and unrecorded user files are preserved. No root/system fcitx5
  writes. `~/.local/share/warp-suite/installed.txt` is the install record.

## Tests and tools

Tests never call the live API, the microphone, the user's fcitx5/DBus session,
the compositor, real media players or the notification server. Use fake
executables on `PATH`, local WebSocket/HTTP servers, a peer-to-peer D-Bus fake,
a fake MPRIS/notification backend, scratch `HOME`/XDG roots and headless GPUI
probes. Owner-assisted live checks are explicit manual steps recorded with
their task; they are not automated tests. The only opt-in live smoke test is
`provider_live_smoke` (`#[ignore]`, requires `WARP_SCRIBE_LIVE_SMOKE=1` and a
real key, uploads no audio).

Useful checks from the app root:

```sh
cargo build --locked --bins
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
scripts/stage-release            # local release dry run (dist/ + SHA256SUMS)
```

Suite-side checks (when working in `../warp-suite`): `scripts/build/build.sh
--app warp-scribe`, `scripts/deploy/deploy.sh --local` (scratch HOME for
verification), `scripts/meta/check-manifests.py`, `check-icons.py`,
`check-docs.py` (the full check-docs can hit a pre-existing linked-app issue in
warp-notes), and the release fixture tests under `tests/`. The suite build
requires CMake + fcitx5 5.1 headers for the hook; a clean kit-only/CI build
does not run the hook, and a requested bundle never silently omits it.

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
