# Status and coverage

This page is the documentation coverage map and current implementation status
for v0.1 Linux. It is deliberately explicit about what is implemented and
verified now. The T39 parity audit and owner acceptance are recorded, and the
T40 app release (`v0.1.42`) and suite pin are in place; the combined suite
release dispatch remains a separate owner decision. The local Whisper Medium
dictation engine (`engine = "whisper"`) is implemented in the current
checkout; it is **not** part of the published v0.1.42 Linux or 0.1.44 Windows
artifacts, and no release or suite pin has been made for it yet.

> **Final release snapshot:** app **0.1.42** (tag `v0.1.42`), the Linux v0.1
> release. T01–T39 are complete and recorded in warp-suite's plan/task
> evidence; the T40 app release/suite pin is in place, while the combined
> suite release dispatch is a separate owner decision. The T11 old-app
> importer and its onboarding/diagnostics/CLI
> surfaces were removed by owner direction on 2026-12-16. Final local gate:
> **131 app tests; 426 core tests + 3 ignored**, fmt/clippy and locked bins
> green. 0.1.39–0.1.42 carry the titlebar/close-to-tray, overlay live-text and
> five-second overlay-watchdog fixes.

## Coverage map

| Document / section | Covers | Primary implementation / evidence |
|---|---|---|
| [README](../README.md) | What Warp Scribe is, engine selection and local Whisper Medium, status, requirements, install, key/onboarding, Right Alt snippet, injection modes, recovery, History view/search/paste/clear/usage, media/tones/notifications, Settings panes/onboarding summary, CLI summary, configuration summary, privacy summary, troubleshooting, development, licence | Plan + T01–T39 cards plus the local-engine checkout; `src/`, `crates/warp-scribe-core`, `addon/`, ADRs |
| [Configuration](configuration.md) | Settings file, all 41 settings fields (+ `schema_version`)/defaults/ranges, FIELDS (40 editable)/panel lists, engine and Live/Batch dictation mode selection, separate `language`/`whisper_language`, batch options, local Whisper engine with selectable pinned models, performance tuning (threads, beam, adaptive encoder window, optional Vulkan device) and retry fallback, Settings UI panes/key verify-store flow/T06 inert labels, injection modes (auto/live/deferred/clipboard/overlay) and the overlay timeout, key precedence, validation, data-file overview | `crates/warp-scribe-core/src/settings.rs`, `whisper/`, `key.rs`, `paths.rs`, `inject.rs`, `session.rs`, `src/ui/settings.rs`, `src/panel.rs`, `src/overlay.rs`, `src/host.rs` |
| [CLI reference](cli.md) | GUI flags, all current CLI commands/flags/exit codes, status JSON (`whisper-medium`/`scribe_v3`), addon, doctor check ids (including `language`, `local_model`, `local_runtime`), verify-key, config/history/usage/copy-last/paste-last/media/transcribe (selected engine), settings (40 keys)/retry-last/history clear | `src/bin/warp-scribe-cli.rs`, `core/src/{doctor,addon_install,transcribe,history,usage,media,inject}.rs`, `core/src/whisper/`, `door.rs` |
| [Privacy](privacy.md) | What leaves the machine (cloud live/retry/transcribe, explicit model download, verify handshake), local route no-audio guarantee, local paths/modes/retention including `models/`, history/recovery, clipboard, notifications, key, addon/door trust, deletion | `paths.rs`, `history.rs`, `recovery.rs`, `media.rs`, `key.rs`, `whisper/`, `addon_install.rs`, `notify.rs` |
| [Troubleshooting](troubleshooting.md) | Doctor-first workflow, common failures and fixes (including local model/download/fallback/switch-back), notifications/retry/fallback behaviour, logs/evidence, reset/repair | `doctor.rs`, `whisper/`, `snippet.rs`, `autostart.rs`, `host.rs`, `addon_install.rs` |
| [AGENTS](../AGENTS.md) | Architecture, MIT/provenance/third-party notices, two bins/headless core, host/asset boundaries, dictation engines/local Whisper Medium, door/CLI, addon/focus token, no-Hyprland-IPC, tones/notifications, data paths, packaging, fake-only tests, commands | Repository rules and current code |
| [Addon README](../addon/README.md) | Addon build/test, payload layout, CMake requirements, CI job | `addon/`, ADR 0002 |
| [ADRs](adr/0001-fcitx5-addon-load.md) | Addon load route (0001), focus token/API (0002), Right Alt snippet (0003), paste/focus Option A (0004), GPUI surfaces/lifecycle (0005), brand (0006) | Recorded gate decisions |
| [Examples: Hyprland](../examples/hyprland/README.md) | Seed snippet, one load line, stub test | `examples/hyprland/warp-scribe.lua`, ADR 0003 |

## Current implementation status

Legend: **verified** = implemented and tested in the current checkout (with the
named evidence); **landed** = in the 0.1.26/0.1.27/0.1.30/0.1.34 baseline, with
owner-assisted desktop checks remaining where the task card records them;
**pending** = later release/audit task (or owner check).

> **Historical status rows.** Rows below record each named task's state and
> evidence at the time it was verified. The former in-repo staging and suite
> build/deploy scripts were removed when packaging moved to the reusable
> `app-release.yml` workflow and the `warp-installer` engine's standalone build,
> with `warp-installer`-driven combined-suite install/uninstall; current commands are in
> [README](../README.md#install) and
> [AGENTS](../AGENTS.md#suite-packaging-and-release). Recorded outcomes are
> unchanged.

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
| One-time importer | T11 | **removed by owner decision (2026-12-16)** | No import code, paths, report, onboarding/diagnostics surfaces, CLI output or tests remain; there is no migration feature |
| Capture + private spool | T12 | verified | `audio.rs`, `spool.rs`, `tests/audio_spool.rs` |
| Scribe provider | T13 | verified with local servers; opt-in live smoke ignored | `provider/`, tests; no live API in automated tests |
| Local Whisper Medium engine | current checkout | **implemented; no release/pin yet.** Selectable `engine` (`elevenlabs` default, `whisper`) and retry-only `fallback_to_local` (default off); four pinned models (`medium_q8_0` default, `medium_q5_0`, `large_v3_turbo_q5_0`, `small_q8_0`) under `~/.warp/scribe/models/` with explicit Settings/onboarding download (`.part`, size+SHA-256 verify, atomic rename) or manual placement; in-process whisper.cpp via whisper-rs; selectable `whisper_threads` (auto or 1–16), `whisper_beam` (1–8, default 5; previews beam 1), `whisper_adaptive_audio_ctx` (short-audio encoder window under 30 s, default off), `whisper_device` (`cpu` default or `vulkan` when built with the optional feature, CPU fallback) and `whisper_model`; fixed live gate (silence 0.6 s, 25 s segment, 5 s/8 s preview, temperature 0, no previous-text conditioning, keyterms + last 30 context words, no overlap); previews never enter the transcript; stop flushes only past the 0.5 s/speech gate; no key or dictation network traffic (only the explicit Hugging Face model download); selected local model id (`whisper-medium` default) in status/history; keyless local `transcribe --file` both modes; `retry-last`/failed-take retry use the selected engine or the verified local fallback; `doctor` adds `local_model`/`local_runtime` and treats a missing key as an OK info note; Settings/onboarding engine choice, conditional fields, model card and engine-aware Finish; status engine label | `settings.rs`, `paths.rs`, `provider/mod.rs`, `recovery.rs`, `session.rs`, `transcribe.rs`, `doctor.rs`, `whisper/`, `src/bin/warp-scribe-cli.rs`, `src/panel.rs`, `src/ui/{settings,onboarding}.rs`, `src/overlay.rs`, `src/core_link.rs`; tests `whisper_model.rs`, `whisper_provider.rs`, `whisper_settings.rs`, updated `doctor.rs`/`recovery.rs`/`provider_realtime.rs` and panel/UI probes. Not in the published v0.1.42/0.1.44 artifacts; release tag, suite pin and owner-assisted live model checks remain separate steps |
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
| Overlay states/presentation | T24 | **landed in 0.1.26** — preparing/listening (partial + 13 bands)/transcribing/done/copied/no-speech/error, timings, reduce motion, `show_popup`; 0.1.42 adds the five-second overdue-card watchdog with a two-second quiet-session heartbeat; owner live still/animation/focus checks passed on 0.1.40; current checkout adds the transparent Windows window, compact glyph/bands, the text-free batch glyph+bands pill and the Linux 85% opaque card background | `overlay.rs`, `overlay_windows.rs`, `hud.rs`, `host.rs`, `core_link.rs` |
| History view/re-paste | T25 | **landed in 0.1.34** — newest-first list, Turkish-lenient search, selectable full-text detail with metadata, Copy, Delete, two-step exact-count clear, usage line, empty states and keyboard list navigation; Paste hides the window without the quit path, settles for external focus, calls the core target/token-verified path once (committed leaves window hidden/external target focused; copied/error reopens History with safe message); Paste disabled during a take; tests `history_probe` (4) | `src/ui/history.rs`, `src/host.rs`, `src/ui/window.rs`, `tests/history_probe.rs`, CLI `tests/cli_parity_a/b_probe.rs`, core `tests/paste_history.rs` |
| Recovery/retry-last | T26 | core/tray landed; **T34 `retry-last` CLI landed in 0.1.27**; retry marker is an empty `0600` metadata-only `<take>.txt` (no transcript text); recovered text is recorded in history when history is enabled (once, source `retry-last`; usage reflects stored entries); delivery remains clipboard-copy under T06 | `recovery.rs`, `spool.rs`, `control.rs`, `tests/recovery.rs`, `tests/cli_parity_b_probe.rs` |
| MPRIS media pause/resume | T27 | core/tray + **T33 `media status`/`media resume` CLI landed**; `media status --json` reads the passive ticket | `media.rs`, `control.rs`, `tests/media.rs`, `tests/cli_parity_a_probe.rs` |
| Tones/notifications | T28 | **landed** — session-owned `TonePlayer` cue timing (start at listening before connect, stop on entering Finalising before drain, error on failure); controller owns production backends; failures `Dictation failed` with Retry where supported; router lost-live/copy notices via `InjectionNotifier` with fixed `Dictation notice` headline, no Retry | `tones.rs`, `notify.rs`, `session.rs`, `control.rs`, `core_link.rs`, tests |
| Doctor/verify-key | T29 | **landed** — full check set including `language`, redaction, exit/JSON contracts, free realtime handshake | `doctor.rs`, `src/bin/warp-scribe-cli.rs`, `tests/doctor.rs`, `tests/doctor_cli_probe.rs` |
| Settings UI A | T30 | **landed in 0.1.30** — General (start at login, close to tray, show popup, reduce motion, shared text size/palette, API key presence/verify current/replace verify-and-save, Open setup), History (enable/retention, Open History/Clear link), Feedback (tones, pause media, held players identity/mode + Resume), Diagnostics (doctor checks/hints refresh); inline validation and mid-take refusal; tests `settings_probe` | `src/ui/settings.rs`, `src/ui/widgets.rs`, `src/panel.rs`, `src/host.rs`, `tests/settings_probe.rs`, `tests/panel_support/mod.rs` |
| Settings UI B | T31 | **landed in 0.1.30** — Dictation (model/language/commit/VAD/keyterms/secondary/background/multilang/keepalive/reconnect/max session, provider fallback note) and Injection (inject mode, live preedit, hold live, commit timeout, clipboard/paste settle with explicit T06 inert labels/notes); live apply, inline errors, mid-take only keyterms; tests `settings_probe` | `src/ui/settings.rs`, `tests/settings_probe.rs` |
| First-run/onboarding | T32 | **landed in 0.1.30** — onboarding page: privacy/cost disclosure, masked key verify/save or env key (env wins, not copied), addon status/install (never restarts fcitx5), generated Right Alt snippet with CLI path/layout variants/load line/manual check, diagnostics, autostart, finish/skip; `onboarding.json` marker, Continue setup/Open setup route; non-blocking; `PanelServices` off foreground; tests `onboarding_probe` | `src/ui/onboarding.rs`, `src/ui/window.rs`, `src/host.rs`, `crates/warp-scribe-core/src/onboarding.rs`, `tests/onboarding_probe.rs`, `tests/panel_support/mod.rs` |
| CLI parity A (offline) | T33 | **landed in 0.1.26** — `config path|check`, `history [--json] [--limit]`, `history search`, `usage [--json]`, `copy-last [--id]`, `media status|resume`, `transcribe --file` (batch/realtime), doctor/verify-key | `src/bin/warp-scribe-cli.rs`, `transcribe.rs`, `tests/cli_parity_a_probe.rs` |
| CLI parity B (live) | T34 | **landed in 0.1.27** — `settings`/`settings get`/`settings set`, `retry-last`, `history clear [--yes]` (count/confirm through the door), and `paste-last [--id]` (token-verified insert with one clipboard-copy fallback) all implemented and tested; History UI/re-paste action landed in 0.1.34 | `src/bin/warp-scribe-cli.rs`, `door.rs`, `control.rs`, `inject.rs`, `tests/cli_parity_b_probe.rs`, `crates/warp-scribe-core/tests/paste_history.rs`, `tests/history_probe.rs` |
| App release pipeline | T35 | verified locally and remotely; `v0.1.42` published from the tag push under owner approval; safe `workflow_dispatch` dry-run path and earlier dry-runs 49659695296 and 49668531487 stay recorded | `.github/workflows/release.yml` (at T35 the app staged itself; it is now a thin caller of the reusable `app-release.yml` with the engine's `build --standalone`); GitHub release `v0.1.42`; Linux tarball + `SHA256SUMS`. The T44 Windows job is now part of the same reusable workflow; no Windows asset is published yet |
| Suite build knobs/payload/hook | T36 | verified (suite commit 5215037a) | `app.toml`: `gui_bin`, `linux_extra_build` (Warp Scribe is Windows-capable and no longer sets `windows_skip`; T44), plus today's `display_name`/`windows_extra`; suite `manifest.py` and the engine's build/package code (the former suite build scripts were replaced); fixture tests |
| Suite assembly/install support | T37 | verified (suite commit 5215037a) | share merge (now `warp-installer suite assemble`); `bundle-install.sh` payload install + exact uninstall (now a shim over `warp-installer`'s `install --bundle`/`uninstall --bundle`); scratch-HOME double install/locator check |
| App asset source | baseline 0.1.26 | **landed** — app-local `src/assets.rs` `EmbedAssets` loads app assets first with `gpui-kit::assets::AllAssets` fallback; `warpui-kit-platform` `assets` feature removed so the CLI stays GPUI-free | `src/assets.rs`, `Cargo.toml` |
| Documentation and AGENTS | T38 | **final read-through updated for the 0.1.42 release**; import/migration and watchdog docs updated; all implementation docs verified; T39/T40 recorded | README, AGENTS, docs/configuration, privacy, troubleshooting, cli, parity |
| Parity audit | T39 | **complete** — owner acceptance recorded; T24 watchdog implemented and T11 import removed by owner direction; remaining documented differences accepted | `warp-suite/tasks/warp-scribe-parity.md`, `warp-suite/tasks/warp-scribe-t39-candidate.md` |
| v0.1 release/pin | T40 | **complete for the app release and suite pin** — `v0.1.42` published; `[apps.warp-scribe]` pin added at `v0.1.42`; suite build/assembly/install verification recorded | Combined suite release dispatch remains separate owner approval |
| Windows slice | T41–T45 | implemented and **owner accepted 2026-12-17**; app source committed as **0.1.44** with suite version 0.2.198. T44 adds the `windows-latest` Rust gate, portable ZIP staging, per-user Inno Setup installer and suite multi-bin Windows staging/shortcut. Local 0.1.43 ZIP and installer were rebuilt and verified; the owner confirmed real-profile Right Alt tap/hold dictation works. The per-app Inno setup was later retired; Windows installation goes through `warp-installer`. Not yet publicly released: first Windows tag/GitHub release and suite pin remain separate publishing actions; remote Linux CI and a separate clean VM were not executed here | No Windows asset in the published Linux `v0.1.42` release; `packaging/windows/` carries `.ico` and portable `README.txt` (the suite engine packages the portable ZIP and the combined/channel installer is `warp-installer`); see [ADR 0007](adr/0007-windows-platform.md) and [Windows parity](windows-parity.md) for evidence and caveats |

## Documented deliberate differences

All v0.1 implementation tasks are complete; T39 recorded the owner's acceptance
on 2026-12-16, and the T11 old-app importer was removed by that direction,
along with its onboarding, diagnostics and CLI surfaces. These documented
behavioural choices remain part of the v0.1.42 release, not hidden by the docs:

1. **`clipboard = "restore"` and `paste_settle_ms` are inert.** The T06
   owner-approved route is clipboard-only; `WaylandClipboard::paste` is never
   called by the router, and `restore` is explicitly noted as inert in
   `inject.rs`. The Settings Injection pane labels these explicitly as
   guarded-paste-only/currently inert, and the docs match; accepted at T39.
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
   launches the app. Accepted at T39 as the intended read-only contract. The
   `language` check id is emitted (see [CLI reference](cli.md#doctor)).
5. **Standalone app release tarball has no installer script.** The app release
   is a suite-compatible bundle (`bin/`, `applications/`, `icons/`, `share/`,
   `LICENSE`/`NOTICE`, `SHA256SUMS`); the combined suite's `bundle-install.sh`
   shim (over `warp-installer`'s `install --bundle` / `uninstall --bundle`) is the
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
7. **No-argument CLI behavior changed deliberately.** `warp-scribe-cli` with
   no arguments prints usage to stderr and exits `2`; the old app printed its
   version and exited `0`. The version answer is `--version`/`-V`. `history
   clear` rejects `--limit` and other unsupported flags (exit `2`, no
   count/clear) rather than silently ignoring them.

The local Whisper Medium engine adds these documented boundaries (current
checkout, no release yet):

8. **Four pinned models, explicit download, no arbitrary picker.** The local
   engine supports `ggml-medium-q8_0.bin` (default), `ggml-medium-q5_0.bin`,
   `ggml-large-v3-turbo-q5_0.bin` and `ggml-small-q8_0.bin`, selected with
   `whisper_model`; there is no unpinned model, arbitrary file picker or
   automatic download. For performance the recommended order on a slow laptop
   is `medium_q5_0`, then `small_q8_0` (lower accuracy). Models are not
   bundled; the app binaries grow because whisper.cpp is compiled in. Manual
   placement under `~/.warp/scribe/models/` is the offline route; there is no
   CLI download command. `doctor` reports the selected model state and never
   downloads it.
9. **No streaming claim.** The local engine is not a streaming recognizer:
   previews refresh every 5 s of audio over the last 8 s and final text
   arrives at a segment boundary (0.6 s trailing silence or the 25 s limit).
   Previews never enter the transcript. The local thresholds, preview beam
   (1), 25 s limit and 30-word context are fixed, not settings; the final beam
   (`whisper_beam`, default 5), adaptive encoder window, thread count and
   device are settings, as is the selected model. With the optional `vulkan`
   Cargo feature the engine can run on the GPU (CPU by default, automatic CPU
   fallback); plain CPU builds need no Vulkan toolchain.
10. **Retry-only fallback; no mid-take or take-start switch.**
    `fallback_to_local = true` is meaningful only while
    `engine = "elevenlabs"` and only a failed take's retry may use the
    verified local model. A missing/invalid model leaves retry on the cloud
    path; a failed local retry leaves the WAV spooled with no automatic cloud
    retry. Mid-take reconnect stays cloud; take-start cloud errors are not
    recovered locally. There is no silent engine switch.
11. **No separate local-only mode and no forced `tr`.** `engine = "whisper"`
    is the local selection; it already avoids the cloud without a second
    "local-only" toggle. `language` remains the ElevenLabs language and
    `whisper_language` is the separate local setting, both defaulting to
    `auto` (Whisper detects and then transcribes in the same pass); a fixed
    2–3 letter code pins it and the MVP never forces Turkish. `keyterms` act
    as Whisper prompt/hotwords. Switching engines never rewrites the other
    engine's language.
12. **No old-app import or migration (unchanged).** The local-engine work does
    not read or import `~/.config/omarchy-scribe`, its key, history or
    language file, and does not add any import surface. History still stores
    text + metadata only (never audio paths), now recording the model name
    the selected local model id (`whisper-medium` default) for local takes and retries; the model file is a separate
    `models/` artifact and no new telemetry was added.

## Verification trail for this final pass

- Markdown links in this repository checked with the same relative-link rule
  as the suite's `scripts/meta/check-docs.py` (excluding links outside the
  repo); no live app or user data used.
- `grep` checks for stale `omarchy-scribe`, `scribe_commit`, old D-Bus names,
  GPL labels and pending/in-flight notes: only provenance, licence and old-addon
  coexistence references remain; the old-app importer and its report/UI/CLI
  references were removed.
- Commands named in [README](../README.md#development) are the repository's
  documented Rust/CMake/version checks; the ignored live smoke test needs
  explicit `WARP_SCRIBE_LIVE_SMOKE=1` and a real key and is never part of CI.
- The current CLI/help text in `src/bin/warp-scribe-cli.rs` is the source for
  the command/flags tables; T34's `history clear`/`paste-last`
  behaviour is covered by `tests/cli_parity_b_probe.rs` and core
  `tests/paste_history.rs`; T25 History view/search/detail/copy/delete/clear and
  the hide/settle/target-verified paste handshake are covered by
  `tests/history_probe.rs` (6); T30–T32 settings/onboarding behaviour is
  covered by `tests/settings_probe.rs` (10) and `tests/onboarding_probe.rs` (6)
  with the panel fakes in `tests/panel_support/`.
- The release workflow dry-run path is in `.github/workflows/release.yml`
  (commit d11c5ca; now a thin caller of the reusable `app-release.yml`); GitHub
  dry-run runs 49659695296 and 49668531487 (`006cb29`) succeeded on main; the
  v0.1.42 release publishes from tag `v0.1.42` under the owner's T39/T40
  approval.
- Local-engine documentation pass (current checkout): the model path, pin URL,
  size and SHA-256, `.part` download/verification flow, live constants, key
  handling, retry fallback, 40 editable settings keys, the selected local model id (`whisper-medium` default)
  status/history model, `local_model`/`local_runtime` doctor checks, Settings
  conditional fields, onboarding Finish/Skip conditions, status engine label
  and `PanelServices` model seam were checked against `settings.rs`,
  `paths.rs`, `provider/mod.rs`, `recovery.rs`, `session.rs`, `transcribe.rs`,
  `doctor.rs`, `crates/warp-scribe-core/src/whisper/`,
  `src/bin/warp-scribe-cli.rs`, `src/panel.rs`, `src/ui/settings.rs`,
  `src/ui/onboarding.rs`, `src/overlay.rs` and `src/core_link.rs`. The
  whisper.cpp (MIT, ggml authors) and whisper-rs (Unlicense) notices were added
  to `NOTICE`. No Whisper model was downloaded, loaded or run as part of this
  documentation pass; the separate manual engineering smoke and the remaining
  owner-assisted live model/inference acceptance checks are recorded in
  [evidence/whisper-local-smoke.md](evidence/whisper-local-smoke.md).
- Import removal: `paths.rs` no longer resolves the old tree; `control::prepare`
  has no import step; there is no import module or tests/fixtures; the onboarding
  probes and settings Diagnostics probe assert that old files stay untouched
  and no import surface/check is rendered. The overlay watchdog is covered by
  `tests/surfaces_probe.rs` overdue/restore and quiet-heartbeat probes plus the
  AppEffects heartbeat assertion in `src/core_link.rs`. Final local gate:
  **131 app tests; 426 core tests + 3 ignored**, fmt/clippy/locked bins and
  `scripts/version.py check` green.
