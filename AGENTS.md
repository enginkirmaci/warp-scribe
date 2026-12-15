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
  retry. The retry path writes a private `<take>.txt` transcript marker that is
  kept as the finished/idempotency marker; history also stores recovered text
  once with source `retry-last`.
- Settings are flat snake_case JSON (`schema_version: 1`) at
  `settings.json`; unknown keys survive, newer schema is left untouched,
  malformed files are reported without crashing startup, and the API key is
  never in settings. `keep_audio`, `key_file` and `osd` do not exist here
  (`osd` → `show_popup`; `keep_audio`/`key_file` are skipped import-only).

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
  recorded. Tray (ksni) runs on its own thread; GPUI never touches D-Bus.

## CLI, door and doctor

- The core door is a token-authenticated loopback listener on
  `127.0.0.1:<random>`; `ipc.token` (`0600`) is published before `ipc.port`
  (`0600`) under `~/.warp/scribe`, a 32-byte random token is fresh per run, and
  both are removed on graceful quit. Requests/responses are one JSON line with
  explicit protocol version/app identity; wrong token/version/command is
  refused without taking the server down. `ping`/`status` answer from the cached
  snapshot; state-changing commands serialize through the controller.
- Current CLI commands: `start`, `stop`, `toggle`, `status [--json]`, `quit`,
  `addon status|install|uninstall`, `doctor [--json] [--online]`, `verify-key`,
  `--version`, `--help`. Planned T33/T34/T26 commands (`config`, `history`,
  `usage`, `copy-last`, `paste-last`, `media`, `retry-last`, `settings`,
  `transcribe`) are not yet in the dispatch at this first-pass docs point; see
  [docs/cli.md](docs/cli.md) and [docs/parity.md](docs/parity.md). Exit codes:
  0 success, 1 failure, 2 usage. Never add auto-launch to hold/state commands.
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
- One-time import from the old app is read-only: map compatible settings
  (`osd` → `show_popup`), skip/report `keep_audio`/`key_file`, resolve old
  `language = "auto"` when the old desktop language file is available, never
  import old history/audio, never write the old tree, require explicit
  confirmation before overwriting existing new settings, and write a report
  without the key value. Legacy/malformed/failed reports are handled as
  documented in `import.rs` (a malformed/failed config is retried once fixed).

## Suite packaging and release

- `app.toml` is lead-owned build metadata: `package = "warp-scribe"`,
  `gui_bin = "warp-scribe"`, `icon_prefix = "warpscribe"`,
  `scalable_svg = "packaging/linux/icons/warpscribe.svg"`,
  `linux_extra_build = "scripts/build-addon"`, `windows_skip = true`.
  Do not edit `app.toml`, `Cargo.toml`, `Cargo.lock`, kit pins or `suite.toml`
  without ownership; report requested key changes to the lead.
- The suite's Linux build stages every bin target of the package, the app's
  `share/` payload, the hook output and uses `gui_bin` in the desktop entry's
  `Exec=`; `share/<path>` installs to `~/.local/share/<path>`. The hook
  `scripts/build-addon <bundle-root>` stages
  `share/warp-scribe/fcitx5/{libwarp_scribe_commit.so,warp_scribe_commit.conf}`
  plus `share/warp-scribe/{LICENSE,NOTICE}`; it is called by both the app
  release and the suite build (never a divergent second addon build). The hook
  needs CMake and fcitx5 5.1.x headers; a missing/failing hook fails the build
  with its diagnostic, and nothing in the build installs system-wide.
- Release staging is `scripts/stage-release` (also used by
  `.github/workflows/release.yml`): tag `v<version>` must match `version.toml`,
  runs the same Rust gate as `ci.yml`, builds both bins with `--locked`, stages
  the bundle via the hook, writes the tar.gz and `SHA256SUMS`. There is no
  Windows job/asset in v0.1. Remote tag/publish/dispatch needs explicit owner
  approval; a local dry run plus `sha256sum -c` is the safe check.
- Packaging assets: `packaging/linux/warp-scribe.desktop` keeps
  `Exec=__WARP_SUITE_BIN__/warp-scribe`, `Icon=warpscribe`,
  `StartupWMClass=warp-scribe`; icons are `packaging/linux/icons/warpscribe-*.png`
  and the scalable SVG. `packaging/windows/warp-scribe.ico` is referenced by
  `build.rs` but the Windows slice is T41–T45 (local Windows build skips this
  app via `windows_skip`). The icon/UX assets are T08's Studio Mic; never reuse
  the old app's icon.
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
