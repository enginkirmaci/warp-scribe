# Warp Scribe Windows parity matrix (T45.1)

Status: **owner accepted — 2026-12-17.** The owner confirmed that the
validations and decisions are complete and authorized committing this
implementation. Platform differences D1–D9 use the owner-accepted defaults in
[ADR 0007](adr/0007-windows-platform.md). The released baseline remains Linux
v0.1.42; committing is not a public Windows release, signing claim, push, tag,
suite pin or combined suite dispatch. Rows below distinguish automated tests,
real API/target probes, owner confirmations and caveats not independently
exercised.

Environment used for the automated results: Windows 11 Pro x64 build 26300,
rustc/cargo 1.99.1 MSVC. Automated tests use fakes, loopback servers and scratch
directories. They do not open the real microphone, inject into real apps, read
or write the real clipboard, show real toasts or write the real Run key during
tests. A manual release-binary smoke is listed separately below.

## Feature parity

| Area | Linux v0.1 baseline | Windows slice | Evidence / remaining difference |
|---|---|---|---|
| Two executables | `warp-scribe` GUI + console CLI, headless core | Same two binaries; GUI is Windows-subsystem in release, CLI stays console | Real `cargo build --release --locked --bins -p warp-scribe` linked both; `warp-scribe-cli.exe --version` printed the family line. |
| Settings | Flat `schema_version: 1` snake_case JSON under `~/.warp/scribe` | Same schema/defaults/clamping and file name under `%USERPROFILE%\.warp\scribe` | Core lib + settings integration + headless app Settings probes pass. Windows warns/re-tightens private ACL; Unix modes unchanged. |
| History, search, usage, clear | Text + metadata only, retention, re-paste/copy fallback | Same shared stores/UI; Windows clipboard is text-only Win32 | Core history/usage tests and History probes pass; real clipboard paste of a real history entry is owner-assisted. |
| API key | Environment first, private key file otherwise; key never printed | Same precedence; file is current-user DPAPI ciphertext with protected owner-only DACL; foreign/corrupt/blob plaintext fails closed | Real temp ACL/DPAPI tests pass. Second-user decrypt and installed-profile inspection pending. |
| Old-app import | No import of `omarchy-scribe` data | Same; only own `%USERPROFILE%\.warp\scribe`; doctor has `no_old_app_import` | Startup/doctor tests pass; no migration path exists. |
| Onboarding | Guided privacy/key/addon/Right Alt/diagnostics/autostart | Windows-native privacy/key, microphone/capture guidance, built-in input, diagnostics and startup; no fcitx5/Hyprland cards or install calls | 4 Windows onboarding probes + Windows UI unit tests; real release binary visibly opened this screen on a fresh scratch profile. Missing microphone is guidance, not a Finish blocker. |
| Audio capture | PipeWire 16 kHz mono PCM16, bounded stop, failure spool | Native WASAPI default console input on worker thread; streaming float/int16/int24/int32 downmix/resample to same chunks; bounded stop/drop and device-loss errors | 21 audio unit tests (pure conversion/fake workers) pass; no automated test opens hardware. An owner-assisted opt-in real probe passed against this host's default `Line In (High Definition Audio Device)`: readiness Ready, **14 complete 1600-sample chunks / 22,400 PCM16 samples** in a bounded 1.5 s session, samples shape-checked and dropped (never logged/retained). Actual audible speech/quality, mute/privacy denial, hot-plug/Bluetooth and mid-take device-loss recovery remain live checks. |
| Live/batch provider | ElevenLabs realtime + batch, model fallback, key redaction, retry-last | Shared Rust HTTP/WebSocket/provider/session; no platform fork | All 25 realtime + 18 batch local-server tests and session/provider suites pass on Windows. Real network/API key not exercised. |
| Dictation trigger | Hyprland-owned Right Alt press/release via CLI | Built-in `RegisterHotKey` on a dedicated thread with `MOD_NOREPEAT`; each press emits one toggle (start, then stop). No low-level keyboard hook, no hold-to-talk and no AltGr handling. | Core mapping tests pass for Ctrl/Shift/Alt modifiers and function/navigation keys (Windows-key combos refused); Windows target full-app check and clippy pass. A real Windows desktop registration and physical press remain owner-assisted. |
| Selectable shortcut | Same normalized `shortcut` setting; Linux generates a consuming Hyprland hold bind (default Right Alt keeps its layout-aware path) | `HotkeyConfig.shortcut`; Windows default `ctrl+shift+space`; `RegisterHotKey` accepts modifiers plus one non-modifier key, and bare f1–f24/navigation keys. `right-alt` and Windows-key combinations are refused before registration; a Win32 refusal is reported to the host and shown in the Settings row. | Windows target check/clippy pass; `register_hotkey_arguments` tests cover Ctrl/Shift/Alt/new key flags, F9, navigation keys and refusal of `right-alt`/Super. Real Windows hot key registration, restart on idle settings change and reserved-combination error display remain owner-assisted. |
| AltGr / mixed layout | Layout-aware bindings so AltGr characters type | Not used on Windows: the trigger is a normal hot key, so AltGr continues to type normally. `right-alt` is Linux-only. | No Windows AltGr safety path remains; the old hook/chord matrix was removed. Real Turkish/mixed-layout typing while a different Windows hotkey is selected remains owner-assisted. |
| Final/live insertion | Token-checked fcitx5 commit; volatile partials can show underlined preedit | Token-bound external HWND final segments use Unicode `SendInput` only, one down/up pair per UTF-16 unit with a 15 ms pause; partials are overlay-only; `live_preedit` is unsupported/inert. `inject = "clipboard"` records the take and copies the finished transcript once at stop with `CF_UNICODETEXT`, never calling `SendInput`; live partials stay overlay-only. `inject = "overlay"` does the same auto-copy and shows the transcript on an interactive result card (Copy / New dictation) that collapses to a microphone after `overlay_collapse_secs`. | 32 input unit tests including Router partials-only, Turkish/surrogate UTF-16, long text, partial cleanup without resend, own/elevated/focus refusal. An opt-in real probe against fresh Windows 11 Notepad found silent rich-edit burst corruption, then verified the paced production fix delivered the full mixed sample exactly **5/5**. With the same production backend, an isolated Edge textarea read back all 63 UTF-16 units exactly and a disposable Windows Terminal command executed and wrote its expected marker. A classic WinForms edit also matched exactly. These are direct fixed-sample engine proofs, not real-mic end-to-end dictation; physical dictation and real focus-refusal scenarios remain owner-assisted. Commits cost about 15 ms per UTF-16 unit, documented in ADR 0007. The clipboard/overlay fake-input and recording-clipboard router proofs and the overlay click/drag/cancel headless probes are automated; a 2026-12-21 production-binary Win32 window-message UI pass exercised hover, click, drag, local cancel and unchanged foreground ownership; hardware-cursor interaction and a real hard-copied clipboard check remain owner-assisted, as does physical dictation accuracy. |
| Focus safety / fallback | Own app-id refused; T06 clipboard-only fallback, no synthetic paste | Fail closed for no foreground, own PID/app, secure/non-Default desktop, unverifiable/protected/different-session, higher integrity, and now any elevated/UIAccess target. Stale token never retargets. Refusal copies uncommitted remainder once as `CF_UNICODETEXT`; paste/restore chord absent. `inject = "clipboard"`/`"overlay"` skip target-hook/focus checks for insertion entirely because they never inject or paste; history re-paste and `retry-last` copy too. Overlay makes the finished result/microphone pointer-interactive; overlay-mode dictation while preparing/listening is interactive for its right-hand cancel X with both cloud and local engines, and the local-Whisper `Transcribing…` card for its right-hand cancel X: it clears `WS_EX_TRANSPARENT` for those states while keeping `WS_EX_NOACTIVATE`/tool window/topmost/layered/DirectComposition, resizes the tool window, remembers a dragged microphone anchor and clamps placement to the monitor work area, and restores click-through for non-overlay dictation and cloud transcribing. The microphone is mapped immediately when overlay mode is selected at startup or at runtime and returns whenever the overlay is idle. Hover only styles the microphone; clicking the idle microphone starts dictation, clicking a collapsed result expands it, and dragging moves it. | Fake target/SendInput/clipboard matrix and pure bottom-centre/interactivity style tests pass; headless overlay probes cover the collapse/hover/click/drag/Copy/New dictation/active-dictation-cancel/local-final-cancel state machine. A production-binary Win32 window-message pass on 2026-12-21 exercised the real non-activating overlay for hover, click, drag and local cancel. Hardware-cursor interaction, real elevated/UAC/lock-screen and physical AltGr remain owner-assisted checks. |
| Clipboard policy | `wl-copy` text-only; clipboard restore/paste settle inert under T06 | Win32 `CF_UNICODETEXT` only, bounded contention retry on blocking worker; restore/paste settle also inert | Fake backend and UTF-16/NUL/retry tests pass. 2026-12-21 fix: `GlobalUnlock` returns FALSE with `GetLastError == NO_ERROR` when the last lock is released, which `windows` 0.62 maps to `Err(S_OK)`; the writer now treats that as success and keeps real failures fatal (movable-memory regression test passes). A real clipboard write remains owner-assisted. |
| Media pause/resume | MPRIS players via D-Bus; crash-safe ticket | SMTC sessions only; pause/play only explicitly enabled controls, no volume/mute, titles never in summaries/status; unsupported players skipped | 6 lib + 21 integration media tests pass with pure mappings/fakes. An opt-in real probe against muted synthetic audio playing in isolated Edge enumerated `MSEdge` with `Playing`, accepted Pause, observed SMTC `Paused`, accepted Play and observed `Playing` again; Edge's element also flipped paused/playing, `set_volume` declined and no volume was touched. An event-driven page must update MediaSession playback state; permanently forcing `"playing"` leaves Windows reporting stale state. Other real players and audible media remain owner checks. Uses D5 proposed default. |
| Cues | Synthesized WAVs, private cache, `pw-play` | Same WAV generator/cache/ACL; `PlaySoundW` on blocking MTA/worker bound | 6 lib + 6 integration tone tests pass. Opt-in real probe generated private scratch WAVs and real `PlaySoundW(SND_SYNC)` accepted Start, Stop, Error and the quiet path with zero warnings; the three synchronous cues took ~652 ms and scratch was removed. Human audibility/volume and missing/wedged output-device behavior remain owner checks. |
| Notifications + Retry | `notify-send`, action when supported | Plain WinRT toast through MIT suite kit; no action advertised, falls back plain; tray/CLI retry remains | 5 lib + 7 integration notify tests pass incl fake publisher/redaction/control-char stripping. Opt-in real probe confirmed `actions_supported=false`; real WinRT publisher accepted one harmless fixed plain notice and returned `Dismissed` in ~50 ms. Visible presentation in Action Center under host notification policy remains owner-confirmed. Uses D6 proposed default. |
| Tray | StatusNotifier/ksni: phase icon, tooltip, left open, menu, host restart | Native `Shell_NotifyIconW` hidden window thread, phase HICON/tooltip, menu/actions/Quit, `TaskbarCreated` re-registration | 13 targeted lib tray tests pass; real release logged successful notification-area registration. Visual icon/menu/Explorer-restart interaction remains owner-assisted. |
| Overlay | Wayland layer-shell non-focusing input-transparent rounded card (transparent surround; card/HUD background 85% opaque) | Same transparent GPUI window with the inset 480×92 rounded card and shadow (DirectComposition premultiplied swap chain) plus native topmost layered click-through/no-activate/toolwindow styles on exact HWND; foreground-monitor DPI-aware bottom-centre placement; batch mode uses the text-free compact glyph+bands pill; the Windows card stays opaque | Overlay lib tests + headless surfaces overlay cases pass, including the transparent Windows options and batch text-free pill probes. 2026-12-21 visibility fix: `WS_EX_LAYERED` now gets `SetLayeredWindowAttributes(LWA_ALPHA, 255)` (without it DWM never composed the window though `IsWindowVisible` was true), and native show/hide/resize calls run off GPUI's App borrow (no `RefCell already borrowed`/`window not found` errors). The real card was captured composited over a foreground window and the layered alpha read back 255 with no callback errors. A 2026-12-21 production-binary Win32 window-message pass at 96 DPI verified the 520×124 listening/local-transcribing window, the 520×196 actionable card, the 104×88 microphone, hover not expanding, click expanding around the anchor, drag relocating to the drop point, collapse remembering it, the local transcribing X cancelling to idle, and unchanged foreground ownership. Hardware-cursor capture, mixed-DPI/multi-monitor drag and the Linux layer-shell drag remain owner-assisted/unverified here (host reports one virtual display only). |
| GUI views | History, Settings, About, onboarding, main window | Same shared GPUI views with Windows-specific honest copy/readiness; native titlebar controls | 62 app lib tests + 66 GUI/lifecycle probe tests pass, plus 2 new pure Windows packaging-regression tests: **130 app tests pass on Windows**. Real release screenshot shows the Windows onboarding page. |
| Single instance / door | Lock file + token-authenticated 127.0.0.1 NDJSON door | Same lock/door protocol; Windows token from `BCryptGenRandom`, ACL-private, fail startup if CSPRNG fails; stale refused loopback connect maps to NotRunning | 23 control integration tests, CLI client probes incl Windows addon refusal. Real release smoke verified second launch forwarding and clean IPC unpublish. |
| Background, close-to-tray, explicit quit | `--background`, close follows setting; only explicit quit releases everything | Same host policy; release GUI has no console; hot key registration lives until explicit GPUI quit | Debug/release smoke: background launched without window, logged hotkey+tray, second launch exited 0/open forwarded, CLI quit exited cleanly. Automated close/settings surfaces probes pass. |
| Autostart | XDG autostart `.desktop` pointing GUI `--background` | One per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\WarpScribe` value pointing installed GUI + `--background`; no admin; only own value touched | Registry store logic tested with in-memory fake; automated Host seam defaults off so probes cannot touch real Run. Real installed GUI created the exact quoted installed exe + `--background` value, which persisted across graceful quit while enabled. On the final workspace release, live CLI-door `settings set start_at_login false/true/false` while the GUI stayed alive removed, recreated exactly, and removed the Run value again. Installer/uninstaller tests exposed and fixed a dangling-value gap: install creates no Run value, uninstall clears only `WarpScribe`; with the per-app Inno setup removed, `warp-installer` uninstall clears HKCU Run values that point at the removed executable. Clicking the rendered Settings checkbox, policy effects and sign-in reboot remain owner checks. |
| CLI surface | Shared lifecycle/history/settings/media etc + Linux `addon` install/uninstall/status | Shared names/JSON/exit codes; `addon` on Windows fails clearly (`--json`: `ok:false,supported:false`), `addon --help` succeeds; Windows help describes Win32 methods | Real binary/version/json/help test + Windows-only cli_client probe. Stale endpoint reports not running. |
| Doctor | Linux addon/PipeWire/Wayland/keybinding checks | Native checks: config/language/key/paths, DPAPI/ACL warnings, `wasapi_capture`, `foreground_input`, `no_old_app_import`, HKCU autostart; no Linux-only ids; read-only/no hardware open | Core lib Windows doctor unit tests pass; real release `doctor --json` on scratch profile produced native checks and exited 1 only for expected missing key. |
| Logs/privacy | Daily shared logs; no keys/transcripts | Same privacy rules; control characters flattened before stop logs/notifications, generic failure headlines, bounded details, no secret values | Static audit completed; tests cover redaction/control handling. The user-invoked tray tooltip/status and explicit CLI outputs remain documented UI surfaces. |
| Packaging/release | Linux tarball v0.1.42, fcitx5 addon, suite pin | Committed Windows 0.1.44 slice: portable ZIP with both exes + LICENSE/NOTICE/README/icon and checksums; the suite engine packages all bins, extras and notices. Per-app Inno setup was retired; Windows installation goes through `warp-installer` | Pre-commit development snapshots were 0.1.42. After owner acceptance and commit version hooks, final **0.1.44** artifacts were rebuilt and verified: `warp-scribe-0.1.44-windows-x64.zip` 15,117,240 bytes SHA256 `0c047ae76e4a6f07350caae5f576c74ea79c75c76c2b4a3b83c64e966eb52077`; the then-produced `warp-scribe-0.1.44-setup-x64.exe` was 11,918,635 bytes (that setup path is now removed). Extracted CLI: `Warp Scribe 0.1.44 (ab2d8df) · windows-port`. Final installer silently installed/uninstalled on this host at the time: installed hash/ProductVersion verified, installed GUI created exact autostart, uninstaller removed it and files. New app packaging invariants + suite Windows tests pass. Separate clean VM and public GitHub release remain unexecuted; artifacts unsigned. |

## Explicitly out of scope for this slice

Windows ARM64, MSI/Microsoft Store, automatic updates, macOS, new providers or
dictation features, TSF/in-target preedit, injection into elevated/UAC/lock
screen windows, administrator-required install, and changing Linux v0.1
behavior. The fcitx5 addon and Hyprland snippet remain Linux-only.

## Verification trail

Run from `C:\Repos\warp-suite` on the Windows x64 host unless noted:

- `cargo clippy -p warp-scribe-core --lib --tests --no-deps -- -D warnings` — passed.
- `cargo clippy -p warp-scribe --lib --bins --tests --no-deps -- -D warnings` — passed.
- `cargo test -p warp-scribe-core --tests` — **437 passed, 0 failed, 7
  ignored** across 23 suites (library plus 22 integration targets). Ignored are
  the live global-hotkey lifecycle check, the opt-in live provider smoke and the
  five opt-in live probes in `windows_live_probe.rs`. The foreground Unicode
  probe was separately run against disposable Notepad; its paced production
  path matched the expected 63 UTF-16 units in 5/5 runs. The same post-fix
  backend read back exactly in a classic WinForms edit and an isolated Edge
  textarea, and executed a command in a disposable Windows Terminal window.
  The live WASAPI probe separately produced 14 shape-checked chunks on the
  default input endpoint; audio samples were dropped without logging. The
  SMTC probe observed a real isolated Edge session transition
  `Playing -> Paused -> Playing`; the cue probe's real `PlaySoundW` accepted
  all cues; the notification probe's real publisher accepted one plain notice.
  Linux-only addon and some Unix permission cases are honestly cfg-gated with
  Linux behavior kept.
- `cargo test -p warp-scribe --tests -- --test-threads=1` — all 12 app probes
  compile; 9 Windows-runnable probes execute **66 integration tests plus 62
  lib tests = 130 passed, 0 failed** after adding the 2 pure installer-invariant tests in `windows_packaging_probe.rs`. Five pre-existing whole-file Linux probes (`cli_parity_a/b`,
  `doctor_cli_probe`, `cli_probe`, `lifecycle_probe`) remain Linux-only.
- `cargo build --release --locked --bins -p warp-scribe` — both binaries built;
  the GUI PE subsystem is 2 (Windows GUI) and the CLI subsystem is 3 (console).
- A real packaging dry run on the then-current Windows staging path (since
  replaced by the `warp-installer` engine's `build --standalone`) produced the
  portable ZIP with both final exes, MIT LICENSE/NOTICE, README and icon.
  Independently extracted CLI/hash verification matched the portable SHA256
  `0c047ae76e4a6f07350caae5f576c74ea79c75c76c2b4a3b83c64e966eb52077`.
  Before the per-app Inno path was removed, the same real stage invocation found a signed local Inno Setup 6.7.3 on the
  user's PATH-prepend, compiled the per-user installer and listed both hashes.
  Real silent install/uninstall and the autostart dangling-value regression are
  detailed in ADR 0007.
- Real release-binary smoke with scratch `USERPROFILE`: normal launch showed the
  Windows onboarding window; background launch kept core/tray/hotkey and answered
  `status --json`; a second launch exited 0 and forwarded open without a second
  core; `quit` released IPC files, stopped the tray/core and exited. The
  temporary `HKCU\...\Run\WarpScribe` value written by that deliberate manual
  launch was removed afterwards. The redacted screenshot is archived at
  `docs/evidence/windows/onboarding-release-smoke.png`.

Linux CI was not executed from this Windows host. Linux branches were kept
cfg-isolated and the suite's Linux workflows were left unchanged for that slice
apart from the separately gated release additions; a Linux runner remains the
authority for the Linux gate. Release packaging has since moved to the reusable
`app-release.yml` workflow and the `warp-installer` engine's standalone build.

## Acceptance status and non-claims

Owner acceptance on 2026-12-17 closes the decision gates D1–D9 and records the
owner's confirmation that the validation pass is complete, including real
Right Alt quick-tap/hold dictation producing a committed outcome with the real
profile. The following remain honest limits of this evidence set rather than
unfinished implementation: human-audible cue/toast confirmation, physical
AltGr/mixed-layout, elevated/UAC/lock-screen and second-user DPAPI scenarios,
other SMTC players, mic quality/hotplug/Bluetooth/device-loss, interactive
tray/overlay/multi-monitor checks and sign-in reboot were not independently
instrumented by the automated agent; a separate clean VM and remote Linux CI
were not executed. Residual GPUI move/resize diagnostic log lines shipped as a
non-blocking cleanup item. The artifacts are unsigned. Public

**2026-12-21 update:** the Windows trigger is now a `RegisterHotKey` toggle
(default Ctrl+Shift+Space); the low-level Right Alt hook, its hold/tap/AltGr
matrix and the earlier real Right Alt hook evidence are historical and no
longer describe the current trigger. The new mapping/refusal tests and the
Windows-target full-app check/clippy are recorded above.
version bump/tag/release/pin and combined suite dispatch were not requested or
performed by this commit.
