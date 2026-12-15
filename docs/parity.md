# Status and coverage

This page is the documentation coverage map and current implementation status
for v0.1 Linux. It is deliberately explicit about what is implemented and
verified now, what owner-assisted checks remain, and the open gaps. The parity
audit itself is T39; the public v0.1 release and suite pin are T40.

> **Final docs snapshot:** app baseline version **0.1.36**, commit `006cb29`
> (T25 History view/search/detail/copy/delete/two-step clear/usage and
> target-verified Paste). **All v0.1 implementation tasks T22–T34 are now
> landed**: 0.1.30 landed T30–T32 (Settings panes, key verify/store flow,
> doctor/import display, Feedback held-player/Resume, T06 inert labels,
> onboarding with `onboarding.json` marker and generated snippet, production
> `PanelServices`); 0.1.27 landed all of T34 (`settings`/`get`/`set`,
> `retry-last`, `history clear`, `paste-last`) plus T28 notice/cue/marker
> fixes; 0.1.26 landed T22–T24 surfaces, T26–T29 core/doctor and T33 CLI.
> Remaining release work is T39 parity audit/owner acceptance and T40
> tag/publish/suite pin (plus the T35 remote dry-run/publish dispatch, still
> owner-approved).

## Coverage map

| Document / section | Covers | Primary implementation / evidence |
|---|---|---|
| [README](../README.md) | What Warp Scribe is, Linux-only status, requirements, install, key/onboarding, Right Alt snippet, injection modes, recovery, History view/search/paste/clear/usage, media/tones/notifications, Settings panes/onboarding summary, CLI summary, configuration summary, migration, privacy summary, troubleshooting, development, licence | Plan + T01–T39 cards; `src/`, `crates/warp-scribe-core`, `addon/`, ADRs |
| [Configuration](configuration.md) | Settings file, all 27 settings fields (+ `schema_version`)/defaults/ranges, FIELDS/panel lists, Settings UI panes/key verify-store flow/T06 inert labels, injection modes, key precedence, validation, data-file overview | `crates/warp-scribe-core/src/settings.rs`, `key.rs`, `paths.rs`, `inject.rs`, `src/ui/settings.rs`, `src/panel.rs` |
| [CLI reference](cli.md) | GUI flags, all current CLI commands/flags/exit codes, status JSON, addon, doctor check ids (including `language`), verify-key, config/history/usage/copy-last/paste-last/media/transcribe, settings/retry-last/history clear | `src/bin/warp-scribe-cli.rs`, `core/src/{doctor,addon_install,transcribe,history,usage,media,inject}.rs`, `door.rs` |
| [Privacy](privacy.md) | What leaves the machine (live, retry, transcribe, verify handshake), local paths/modes/retention, history/recovery, migration read-only, clipboard, notifications, key, addon/door trust, deletion | `paths.rs`, `history.rs`, `recovery.rs`, `media.rs`, `import.rs`, `key.rs`, `addon_install.rs`, `notify.rs` |
| [Troubleshooting](troubleshooting.md) | Doctor-first workflow, common failures and fixes, notifications/retry/fallback behaviour, logs/evidence, reset/repair | `doctor.rs`, `snippet.rs`, `autostart.rs`, `host.rs`, `addon_install.rs` |
| [AGENTS](../AGENTS.md) | Architecture, MIT/provenance, two bins/headless core, host/asset boundaries, door/CLI, addon/focus token, no-Hyprland-IPC, tones/notifications, data paths, packaging, fake-only tests, commands | Repository rules and current code |
| [Addon README](../addon/README.md) | Addon build/test, payload layout, CMake requirements, CI job | `addon/`, ADR 0002 |
| [ADRs](adr/0001-fcitx5-addon-load.md) | Addon load route (0001), focus token/API (0002), Right Alt snippet (0003), paste/focus Option A (0004), GPUI surfaces/lifecycle (0005), brand (0006) | Recorded gate decisions |
| [Examples: Hyprland](../examples/hyprland/README.md) | Seed snippet, one load line, stub test | `examples/hyprland/warp-scribe.lua`, ADR 0003 |

## Current implementation status

Legend: **verified** = implemented and tested in the current checkout (with the
named evidence); **landed** = in the 0.1.26/0.1.27/0.1.30/0.1.34 baseline, with
owner-assisted desktop checks remaining where the task card records them;
**pending** = later release/audit task (or owner check).

| Area | Task | Current state | Evidence / remaining |
|---|---|---|---|
| MIT scaffold, two bins, headless core | T01 | verified | Cargo package `warp-scribe` + `crates/warp-scribe-core`; locked build/test; version script |
| App CI | T02 | verified | `.github/workflows/ci.yml` Rust gate + addon job |
| Addon load route and coexistence | T03 | verified route; owner-assisted live install recorded | ADR 0001; `addon status/install`; old `/scribe` untouched |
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
| History/usage | T18 | verified core + CLI reads (`history`, `usage`, `copy-last`); History view uses the same stored history/usage (T25 landed 0.1.34) | `history.rs`, `usage.rs`, tests; `tests/cli_parity_a_probe.rs`, `tests/history_probe.rs` |
| Controller/door | T19 | verified | `control.rs`, `door.rs`, `instance.rs`, tests |
| CLI lifecycle/addon | T20 | verified | `src/bin/warp-scribe-cli.rs`, `tests/cli_probe.rs`, `cli_client_probe.rs` |
| Walking-skeleton host | T21 | verified (live spot check); internal build only | `src/main.rs`, `host.rs`, `core_link.rs`, probes |
| Main window shell + About | T22 | **landed in 0.1.26** — family titlebar/rail, History view landed in 0.1.34, About (MIT identity, version/commit/channel, installed siblings, `Copy version`, licence dialog), Settings panes landed in 0.1.30; window box persistence/capture hooks | `src/ui/window.rs`, `src/ui/history.rs`, `src/ui/about.rs`, `src/ui/settings.rs`, `src/host.rs`, `tests/surfaces_probe.rs`, `tests/settings_probe.rs`, `tests/history_probe.rs` |
| Tray, autostart, close-to-tray | T23 | **landed in 0.1.26** — full tray menu/tooltip/icons, XDG `--background` autostart, live `close_to_tray`/`start_at_login`; owner-assisted live tray/login check remains per card where unrecorded | `tray.rs`, `autostart.rs`, `host.rs`; docs describe the landed behaviour |
| Overlay states/presentation | T24 | **landed in 0.1.26** — preparing/listening (partial + 13 bands)/transcribing/done/copied/no-speech/error, timings, reduce motion, `show_popup`; owner-assisted live still/animation/focus pass remains per card | `overlay.rs`, `hud.rs`, `host.rs` |
| History view/re-paste | T25 | **landed in 0.1.34** — newest-first list, Turkish-lenient search, selectable full-text detail with metadata, Copy, Delete, two-step exact-count clear, usage line, empty states and keyboard list navigation; Paste hides the window without the quit path, settles for external focus, calls the core target/token-verified path once (committed leaves window hidden/external target focused; copied/error reopens History with safe message); Paste disabled during a take; tests `history_probe` (4) | `src/ui/history.rs`, `src/host.rs`, `src/ui/window.rs`, `tests/history_probe.rs`, CLI `tests/cli_parity_a/b_probe.rs`, core `tests/paste_history.rs` |
| Recovery/retry-last | T26 | core/tray landed; **T34 `retry-last` CLI landed in 0.1.27**; retry marker is an empty `0600` metadata-only `<take>.txt` (no transcript text); recovered text is recorded in history when history is enabled (once, source `retry-last`; usage reflects stored entries); delivery remains clipboard-copy under T06 | `recovery.rs`, `spool.rs`, `control.rs`, `tests/recovery.rs`, `tests/cli_parity_b_probe.rs` |
| MPRIS media pause/resume | T27 | core/tray + **T33 `media status`/`media resume` CLI landed**; `media status --json` reads the passive ticket | `media.rs`, `control.rs`, `tests/media.rs`, `tests/cli_parity_a_probe.rs` |
| Tones/notifications | T28 | **landed** — session-owned `TonePlayer` cue timing (start at listening before connect, stop on entering Finalising before drain, error on failure); controller owns production backends; failures `Dictation failed` with Retry where supported; router lost-live/copy notices via `InjectionNotifier` with fixed `Dictation notice` headline, no Retry | `tones.rs`, `notify.rs`, `session.rs`, `control.rs`, `core_link.rs`, tests |
| Doctor/verify-key | T29 | **landed** — full check set including `language`, redaction, exit/JSON contracts, free realtime handshake | `doctor.rs`, `src/bin/warp-scribe-cli.rs`, `tests/doctor.rs`, `tests/doctor_cli_probe.rs` |
| Settings UI A | T30 | **landed in 0.1.30** — General (start at login, close to tray, show popup, reduce motion, shared text size/palette, API key presence/verify current/replace verify-and-save, Open setup, Open import report), History (enable/retention, Open History/Clear link), Feedback (tones, pause media, held players identity/mode + Resume), Diagnostics (doctor checks/hints refresh, import report); inline validation and mid-take refusal; tests `settings_probe` | `src/ui/settings.rs`, `src/ui/widgets.rs`, `src/panel.rs`, `src/host.rs`, `tests/settings_probe.rs` (8), `tests/panel_support/mod.rs` |
| Settings UI B | T31 | **landed in 0.1.30** — Dictation (model/language/commit/VAD/keyterms/secondary/background/multilang/keepalive/reconnect/max session, provider fallback note) and Injection (inject mode, live preedit, hold live, commit timeout, clipboard/paste settle with explicit T06 inert labels/notes); live apply, inline errors, mid-take only keyterms; tests `settings_probe` | `src/ui/settings.rs`, `tests/settings_probe.rs` |
| First-run/onboarding | T32 | **landed in 0.1.30** — onboarding page: privacy/cost disclosure, masked key verify/save or env/imported key (env wins, not copied), import report, addon status/install (never restarts fcitx5), generated Right Alt snippet with CLI path/layout variants/load line/manual check, diagnostics, autostart, finish/skip; `onboarding.json` marker, Continue setup/Open setup route; non-blocking; `PanelServices` off foreground; tests `onboarding_probe` | `src/ui/onboarding.rs`, `src/ui/window.rs`, `src/host.rs`, `crates/warp-scribe-core/src/onboarding.rs`, `tests/onboarding_probe.rs` (6), `tests/panel_support/mod.rs` |
| CLI parity A (offline) | T33 | **landed in 0.1.26** — `config path|check`, `history [--json] [--limit]`, `history search`, `usage [--json]`, `copy-last [--id]`, `media status|resume`, `transcribe --file` (batch/realtime), doctor/verify-key | `src/bin/warp-scribe-cli.rs`, `transcribe.rs`, `tests/cli_parity_a_probe.rs` |
| CLI parity B (live) | T34 | **landed in 0.1.27** — `settings`/`settings get`/`settings set`, `retry-last`, `history clear [--yes]` (count/confirm through the door), and `paste-last [--id]` (token-verified insert with one clipboard-copy fallback) all implemented and tested; History UI/re-paste action landed in 0.1.34 | `src/bin/warp-scribe-cli.rs`, `door.rs`, `control.rs`, `inject.rs`, `tests/cli_parity_b_probe.rs`, `crates/warp-scribe-core/tests/paste_history.rs`, `tests/history_probe.rs` |
| App release pipeline | T35 | verified locally and remotely; safe `workflow_dispatch` dry-run path landed (commit d11c5ca; dry_run default true uploads artifacts and never publishes; publish only tag push or explicit dry_run=false on a v<version> tag ref); GitHub dry-runs 49659695296 and 49668531487 (on `006cb29`) both succeeded (gate/build/stage/checksum/upload, publish skipped); publishing still needs owner approval | `.github/workflows/release.yml`, `scripts/stage-release`; local dry run tarball + `sha256sum -c`; artifact `warp-scribe-release-linux`; no Windows job |
| Suite build knobs/payload/hook | T36 | verified (suite commit 5215037a, suite 0.2.195) | `app.toml`: `gui_bin`, `linux_extra_build`, `windows_skip = true`; suite `manifest.py`/`build.sh`/`build.ps1`; fixture tests |
| Suite assembly/install support | T37 | verified (suite commit 5215037a) | `suite-assemble.sh` share merge; `bundle-install.sh` payload install + exact uninstall; scratch-HOME double install/locator check |
| App asset source | baseline 0.1.26 | **landed** — app-local `src/assets.rs` `EmbedAssets` loads app assets first with `gpui-kit::assets::AllAssets` fallback; `warpui-kit-platform` `assets` feature removed so the CLI stays GPUI-free | `src/assets.rs`, `Cargo.toml` |
| Documentation and AGENTS | T38 | **final read-through updated against 0.1.36 / 006cb29**; all implementation docs verified; T39/T40 release work remains | README, AGENTS, docs/configuration, privacy, troubleshooting, cli, parity |
| Parity audit | T39 | pending | Rebuild old-app inventory; owner acceptance |
| v0.1 release/pin | T40 | pending (no public tag/pin before T39) | Only after Checkpoint F; remote release dispatch needs owner approval |
| Windows slice | T41–T45 | out of scope for v0.1; `windows_skip = true` keeps local Windows build green | No Windows asset in the app release; packaging has `.ico`/resource only |

## Code gaps and points to confirm at T39

All v0.1 implementation tasks T22–T34 were landed by 0.1.34 (the remaining
pending rows in the table are T39/T40 release work and owner-assisted desktop
checks recorded on their task cards). These are the honest residual points
from the final tree, not hidden by the docs:

1. **`clipboard = "restore"` and `paste_settle_ms` are inert.** The T06
   owner-approved route is clipboard-only; `WaylandClipboard::paste` is never
   called by the router, and `restore` is explicitly noted as inert in
   `inject.rs`. The Settings Injection pane labels these explicitly as
   guarded-paste-only/currently inert, and the docs match; T39 should confirm
   the wording remains honest until an approved paste route exists.
2. **Production retry delivery is clipboard-copy under Option A.** The retry
   path calls the paste seam once, which refuses (`PASTE_FALLBACK_ENABLED =
   false`), then copies once, so the result is `copied` rather than `pasted`
   (the safe summary says the text is on the clipboard and in history when
   history is enabled). That does not conflict with the "at most once"
   requirement; revisit if an approved paste route lands.
3. **Retry markers are empty metadata-only files.** `<take>.txt` is empty
   (`0600`) and never carries transcript text; an old text sidecar from the
   old app is still respected as a finished marker. The recovered text is
   recorded in history when history is enabled (once, source `retry-last`;
   usage reflects the stored entries); docs reflect this.
4. **`doctor`'s `app` check fails when the app is not running.** This makes a
   standalone doctor run exit 1 with no app; it is documented, and doctor never
   launches the app. T39 should confirm that this severity is the intended
   contract (the old app could diagnose a stopped daemon similarly). The
   `language` check id is emitted (see [CLI reference](cli.md#doctor)).
5. **Standalone app release tarball has no installer script.** The app release
   is a suite-compatible bundle (`bin/`, `applications/`, `icons/`, `share/`,
   `LICENSE`/`NOTICE`, `SHA256SUMS`); the suite's `bundle-install.sh` is the
   per-user installer and resolves the desktop `Exec=` placeholder. A user
   extracting the app tarball alone runs `bin/warp-scribe` directly and can use
   `bin/warp-scribe-cli addon install` (payload found via
   `<exe-dir>/../share/warp-scribe/fcitx5`); the desktop entry still contains
   `__WARP_SUITE_BIN__` until a suite install or manual edit resolves it. This
   is by design but is documented explicitly here.
6. **`media status --json` can expose private ticket fields.** Unlike the
   running-app door status (identity + mode only), the standalone command reads
   `media-pause.json` directly and prints bus/identity/title/hold-volume. This
   is documented in [Privacy](privacy.md) and the CLI reference; do not post
   that output publicly.
7. **Confirmed import overwrite is not exposed in the UI/CLI.** Onboarding and
   Settings → Diagnostics display the import report, including
   `needs_confirmation` when new Warp Scribe settings already exist, and the
   core supports an explicitly confirmed run (`control::prepare(env, true)` /
   `ImportOptions::confirmed`). No UI or CLI action currently invokes that
   confirmed path, so existing new settings cannot be overwritten from the
   shipped surfaces; docs say so and the gap is left for T39/T40 review.
8. **No-argument CLI behavior changed deliberately.** `warp-scribe-cli` with
   no arguments prints usage to stderr and exits `2`; the old app printed its
   version and exited `0`. The version answer is `--version`/`-V`. `history
   clear` rejects `--limit` and other unsupported flags (exit `2`, no
   count/clear) rather than silently ignoring them.
9. **No 5-second overlay audit watchdog.** The old app hid an overdue overlay
   when its daemon stopped reporting; in Warp Scribe the overlay is removed
   when the core phase leaves the active states, on explicit quit, or when the
   process exits/crashes (the layer dies with its Wayland client). A hung core
   thread while a take is active is not auto-hidden by a separate watchdog;
   this residual should be confirmed or explicitly accepted at T39.

## Verification trail for this final pass

- Markdown links in this repository checked with the same relative-link rule
  as the suite's `scripts/meta/check-docs.py` (excluding links outside the
  repo); no live app or user data used.
- `grep` checks for stale `omarchy-scribe`, `scribe_commit`, old D-Bus names,
  GPL labels and pending/in-flight T25/T30–T32/T34 notes: only intentional
  migration/old-addon coexistence references remain.
- Commands named in [README](../README.md#development) are the repository's
  documented Rust/CMake/version checks; the ignored live smoke test needs
  explicit `WARP_SCRIBE_LIVE_SMOKE=1` and a real key and is never part of CI.
- The current CLI/help text in `src/bin/warp-scribe-cli.rs` (0.1.36 baseline)
  is the source for the command/flags tables; T34's `history clear`/`paste-last`
  behaviour is covered by `tests/cli_parity_b_probe.rs` and core
  `tests/paste_history.rs`; T25 History view/search/detail/copy/delete/clear and
  the hide/settle/target-verified paste handshake are covered by
  `tests/history_probe.rs` (6); T30–T32 settings/onboarding behaviour is
  covered by `tests/settings_probe.rs` (10) and `tests/onboarding_probe.rs` (6)
  with the panel fakes in `tests/panel_support/`.
- The release workflow dry-run path is in `.github/workflows/release.yml`
  (commit d11c5ca); GitHub dry-run runs 49659695296 and 49668531487 (`006cb29`) succeeded on main
  (gate/build/stage/checksum/artifact upload; publish skipped). Publishing and
  the T39/T40 release gates remain owner actions.
