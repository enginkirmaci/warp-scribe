# Status and coverage

This page is the documentation coverage map for the first pass of T38 and the
current implementation status on the way to v0.1 Linux. It is deliberately
explicit about what is implemented and verified now and what is still landing
with T22–T34. The parity audit itself is T39; the public v0.1 release and suite
pin are T40.

> **First-pass snapshot:** application version 0.1.25. T22–T34 were still
> landing while this page was written; re-check the "current state" column at
> the final documentation read-through before calling the docs final.

## Coverage map

| Document / section | Covers | Primary implementation / evidence |
|---|---|---|
| [README](../README.md) | What Warp Scribe is, Linux-only status, requirements, install, key/onboarding, Right Alt snippet, injection modes, recovery, history/usage, media/tones/notifications, CLI summary, configuration summary, migration, privacy summary, troubleshooting, development, licence | Plan + T01–T39 cards; `src/`, `crates/warp-scribe-core`, `addon/`, ADRs |
| [Configuration](configuration.md) | Settings file, all 29 schema fields/defaults/ranges, FIELDS/panel lists, injection modes, key precedence, validation, data-file overview | `crates/warp-scribe-core/src/settings.rs`, `key.rs`, `paths.rs`, `inject.rs` |
| [CLI reference](cli.md) | Current GUI flags, current CLI commands/flags/exit codes, status JSON, addon commands, doctor check ids, verify-key, planned T33/T34 commands | `src/bin/warp-scribe-cli.rs`, `core/src/doctor.rs`, `addon_install.rs`, `door.rs` |
| [Privacy](privacy.md) | What leaves the machine, every local path/mode/retention, history/recovery storage, migration read-only behaviour, clipboard, key, addon/door trust, deletion | `paths.rs`, `history.rs`, `recovery.rs`, `media.rs`, `import.rs`, `key.rs`, `addon_install.rs` |
| [Troubleshooting](troubleshooting.md) | Doctor-first workflow, common failures and fixes, logs/evidence, reset/repair | `doctor.rs`, `snippet.rs`, `autostart.rs`, `host.rs`, `addon_install.rs` |
| [AGENTS](../AGENTS.md) | Developer/agent architecture, MIT/provenance rules, two bins/headless core, door/CLI, addon names/loader/focus token, no-Hyprland-IPC, data paths, packaging, fake-only tests, commands | Repository rules and current code |
| [Addon README](../addon/README.md) | Addon build/test, payload layout, CMake requirements, CI job | `addon/`, ADR 0002 |
| [ADRs](adr/0001-fcitx5-addon-load.md) | Addon load route (0001), focus token/API (0002), Right Alt snippet (0003), paste/focus gate Option A (0004), GPUI surfaces/lifecycle (0005), brand (0006) | Recorded gate decisions |
| [Examples: Hyprland](../examples/hyprland/README.md) | Seed snippet, one load line, stub test | `examples/hyprland/warp-scribe.lua`, ADR 0003 |

## Current implementation status

Legend: **verified** = implemented and tested in the current checkout (with the
named evidence); **implemented / live-check pending** = code and headless tests
exist, owner-assisted desktop check still belongs to the task; **landing** =
T22–T34 work not complete in the current tree; **pending** = later task.

| Area | Task | Current state | Evidence / remaining |
|---|---|---|---|
| MIT scaffold, two bins, headless core | T01 | verified | Cargo package `warp-scribe` + `crates/warp-scribe-core`; `cargo build/test --locked`; version script |
| App CI | T02 | verified | `.github/workflows/ci.yml` Rust gate + addon job |
| Addon load route and coexistence | T03 | verified route; owner-assisted live install recorded | ADR 0001; `warp-scribe-cli addon status/install`; old `/scribe` untouched |
| Focus-token contract | T04 | verified automated; full live app matrix still owner-assisted pending | ADR 0002; addon CTest; `inject.rs` token router; `doctor` probe |
| Native Right Alt snippet | T05 | snippet/stub verified; real-session owner check pending | `examples/hyprland/`, `snippet.rs`, ADR 0003, `lua examples/hyprland/test_warp_scribe.lua` |
| T06 focus/paste gate | T06 | Option A approved; implemented as clipboard-only | ADR 0004; `PASTE_FALLBACK_ENABLED = false`; `inject.rs`; no synthetic paste |
| GPUI overlay/tray/lifecycle gate | T07 | verified probes + agent-run desktop checks; pointer/multi-monitor owner check pending | ADR 0005; `src/host.rs`, `tray.rs`, `overlay.rs` |
| New icon/brand | T08 | verified | ADR 0006; `packaging/linux/icons/warpscribe*`; suite icon check |
| Kit per-app licence/About | T09 | verified | suite kit `kits-v0.2.193`, `AppId::Scribe` |
| Settings/key store | T10 | verified | `settings.rs`, `key.rs`, tests in `crates/warp-scribe-core/tests/settings.rs` |
| One-time importer | T11 | verified | `import.rs`, fixtures, `tests/import.rs` |
| Capture + private spool | T12 | verified | `audio.rs`, `spool.rs`, `tests/audio_spool.rs` |
| Scribe provider | T13 | verified with local servers; opt-in live smoke ignored | `provider/`, tests; no live API in automated tests |
| Production addon | T14 | verified build/tests | `addon/`, CTest, `scripts/build-addon`, `app.toml linux_extra_build` |
| Addon client/install | T15 | verified with fakes + live owner check recorded | `fcitx.rs`, `addon_install.rs`, tests |
| Input router | T16 | verified | `inject.rs`, `tests/inject.rs`, `paste_fallback.rs` tests |
| Session state machine | T17 | verified | `session.rs`, `tests/session.rs` |
| History/usage | T18 | verified core | `history.rs`, `usage.rs`, tests; History UI is T25 (landing) |
| Controller/door | T19 | verified | `control.rs`, `door.rs`, `instance.rs`, tests |
| CLI lifecycle/addon | T20 | verified | `src/bin/warp-scribe-cli.rs`, `tests/cli_probe.rs`, `cli_client_probe.rs` |
| Walking-skeleton host | T21 | verified (live spot check); internal build only | `src/main.rs`, `host.rs`, `core_link.rs`, probes |
| Main window shell + About | T22 | **landing** — current `src/ui/window.rs` is still the T21 placeholder; `src/ui/about.rs` and host section/window-box support exist | Final History/Settings/About navigation and licence dialog need T22 completion + read-through |
| Tray, autostart, close-to-tray | T23 | implemented in code; owner-assisted live tray/login check pending | `tray.rs`, `autostart.rs`, `host.rs` (close_to_tray, start_at_login); docs describe behaviour |
| Overlay states/presentation | T24 | implemented in code; owner-assisted live still/animation/focus check pending | `overlay.rs`, `hud.rs`, `host.rs`; `show_popup`/`reduce_motion` wired |
| History view/re-paste | T25 | **landing** — core history/search/clear and host history handle exist; History pane UI is not in the window yet | Docs mark the UI and target hand-off as pending |
| Recovery/retry-last | T26 | core + tray retry implemented; CLI `retry-last` still landing (T26/T33) | `recovery.rs`, `control.rs` RetryLast, tray row; tests `tests/recovery.rs` |
| MPRIS media pause/resume | T27 | core + tray Resume media implemented; CLI `media` still landing (T33) | `media.rs`, `control.rs`, tray row; tests `tests/media.rs` |
| Tones/notifications | T28 | implemented in controller; live check optional | `tones.rs`, `notify.rs`, tests; no Omarchy helper |
| Doctor/verify-key | T29 | implemented and tested | `doctor.rs`, `src/bin/warp-scribe-cli.rs`, `tests/doctor.rs`, `tests/doctor_cli_probe.rs` |
| Settings UI A | T30 | **landing** — no settings panes in the window yet | Core settings API/door ready; docs describe eventual controls |
| Settings UI B | T31 | **landing** — same | Core settings validation ready |
| First-run/onboarding | T32 | **landing** — snippet generator exists (`snippet.rs`), no onboarding UI yet; `doctor keybinding` hint points at it | Docs mark generated snippet/onboarding pending; seed example available |
| CLI parity A (offline) | T33 | **landing** — `config`, `history`, `usage`, `copy-last`, `media`, `transcribe` not yet in CLI | Documented as planned in [CLI reference](cli.md) |
| CLI parity B (live) | T34 | **landing** — `settings`, `history clear`, `paste-last`, `retry-last` not yet in CLI | Documented as planned |
| App release pipeline | T35 | verified locally (tag/publish dispatch pending owner) | `.github/workflows/release.yml`, `scripts/stage-release`; local dry-run tarball + `sha256sum -c`; no Windows job |
| Suite build knobs/payload/hook | T36 | verified (suite commit 5215037a, suite 0.2.195) | `app.toml`: `gui_bin`, `linux_extra_build`, `windows_skip = true`; suite `manifest.py`/`build.sh`/`build.ps1`; fixture tests |
| Suite assembly/install support | T37 | verified (suite commit 5215037a) | `suite-assemble.sh` share merge; `bundle-install.sh` payload install + exact uninstall; scratch-HOME double install/locator check |
| Documentation and AGENTS | T38 | **first pass (this page)**; final read-through pending T22–T34 | README, AGENTS, docs/configuration, privacy, troubleshooting, cli, parity |
| Parity audit | T39 | pending | Rebuild old-app inventory; owner acceptance |
| v0.1 release/pin | T40 | pending (no public tag/pin before T39) | Only after Checkpoint F; remote release dispatch needs owner approval |
| Windows slice | T41–T45 | out of scope for v0.1; `windows_skip = true` keeps local Windows build green | No Windows asset in the app release; packaging has `.ico`/resource only |

## Code gaps and points to confirm at T39

These are honest findings from the current tree, not hidden by the docs:

1. **Current UI is behind the plan in this checkout.** `src/ui/window.rs` is
   still the T21 status placeholder; History/Settings/About panes and first-run
   onboarding are T22/T25/T30/T31/T32 work in flight. The docs above describe
   the intended behaviour and mark those surfaces as landing; they must be
   re-read against the final views.
2. **CLI command set is partial at first pass.** `warp-scribe-cli` currently
   dispatches only lifecycle (`start`, `stop`, `toggle`, `status`, `quit`),
   `addon`, `doctor` and `verify-key`. The planned `config`, `history`, `usage`,
   `copy-last`, `paste-last`, `media`, `retry-last`, `settings` and `transcribe`
   commands are T33/T34/T26 work; [CLI reference](cli.md) marks them pending.
3. **`clipboard = "restore"` and `paste_settle_ms` are currently inert.** The
   T06 owner-approved route is clipboard-only; `WaylandClipboard::paste` is
   never called by the router, and `restore` is explicitly noted as inert in
   `inject.rs`. The settings remain in the schema and are documented as
   reserved/inert for v0.1. T39 should confirm the UI wording does not promise
   restore before a paste route exists.
4. **Retry markers retain recovered transcript text.** `retry-last` writes a
   private `<take>.txt` sidecar (`0600`) containing the recovered text before
   delivery and keeps it as the finished/idempotency marker after deleting the
   WAV; the pruner never deletes `.txt` markers. History also stores the text
   (deliberate for recovered takes). This does not conflict with deleting
   successful *live* take audio, but the "no successful audio or sidecar"
   wording from T12 should be read as live-take success; T39/privacy review
   should confirm the marker retention is intended (or change it to an empty
   marker) before release.
5. **Production retry delivery is clipboard-copy under Option A.** The retry
   path calls the paste seam once, which refuses (`PASTE_FALLBACK_ENABLED =
   false`), then copies once, so the result is `copied` rather than `pasted`.
   The T26 card's "inserts at most once" is satisfied as "never more than
   once"; docs state the real v0.1 outcome. Revisit if an approved paste route
   lands.
6. **`doctor` has a defined `LANGUAGE` check id that is not emitted.** The
   current `ids` module declares `language`, but no check in the current
   `check_paths` emits it (the old app had a language check). Either a check is
   coming with a later task or the constant is unused; the docs do not claim a
   language check. Clean up or implement before T39 parity review.
7. **`doctor`'s `app` check fails when the app is not running.** This makes a
   standalone doctor run exit 1 with no app; it is documented, and doctor never
   launches the app. T39 should confirm that this severity is the intended
   contract (old doctor could diagnose a stopped daemon similarly).
8. **Standalone app release tarball has no installer script.** The app release
   is a suite-compatible bundle (`bin/`, `applications/`, `icons/`, `share/`,
   `LICENSE`/`NOTICE`, `SHA256SUMS`); the suite's `bundle-install.sh` is the
   per-user installer and resolves the desktop `Exec=` placeholder. A user
   extracting the app tarball alone runs `bin/warp-scribe` directly and can use
   `bin/warp-scribe-cli addon install` (payload found via
   `<exe-dir>/../share/warp-scribe/fcitx5`); the desktop entry still contains
   `__WARP_SUITE_BIN__` until a suite install or manual edit resolves it. This
   is by design but is documented explicitly here.

## Verification trail for this first pass

- Markdown links in this repository checked with the same relative-link rule
  as the suite's `scripts/meta/check-docs.py` (excluding links outside the
  repo); no live app or user data used.
- `grep` checks for stale `omarchy-scribe`, `scribe_commit`, old D-Bus names
  and GPL labels: only intentional migration/old-addon coexistence references
  remain (see T38 report to the lead).
- Commands named in [README](../README.md#development) are the repository's
  documented Rust/CMake/version checks; the ignored live smoke test needs
  explicit `WARP_SCRIBE_LIVE_SMOKE=1` and a real key and is never part of CI.
