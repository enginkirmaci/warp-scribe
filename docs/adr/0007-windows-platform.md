# ADR 0007 â€” Native Windows platform slice (T41â€“T45)

Status: **owner accepted â€” 2026-12-17.** The owner explicitly confirmed that
the validations and decisions are complete and authorized committing the
implementation. D1â€“D9 below are therefore owner-accepted decisions, and the
owner-confirmed real-profile Right Alt takes are part of the evidence.
This acceptance is not a public release: no tag, push, GitHub release,
signing identity or suite pin has been published. Automated, live-API,
owner-confirmed and not-independently-executed checks remain distinguished in
the evidence ledger below.

Date: 2026-12-17
Owner checkout: `C:\Developments\warp-suite` / `C:\Developments\warp-scribe`.
The implementation mirror used for builds is `C:\Repos\warp-suite`; verified
sources and evidence were synced back to the owner checkout before commit.

> **Superseded pin note (2026-12-17):** the `gpui-pre` /
> `gpui-pre-windows` / `gpui-kit` stack observed for this slice is historical.
> The app now pins official crates.io `gpui 0.3.0` / `gpui-kit 1.0.0` and kit
> tag `kits-v0.2.203`; the Windows overlay opens hidden (`show: false`) and is
> shown only after the native styling/placement adapter runs.

> **Trigger supersession (2026-12-21):** the Windows dictation trigger is now
> a `RegisterHotKey` toggle (Windows default Ctrl+Shift+Space) owned by the
> host; `right-alt` and Windows-key combinations are refused on Windows. The
> low-level `WH_KEYBOARD_LL` Right Alt hook, hold/tap/AltGr matrix and
> "hook" references below are historical and no longer describe the current
> trigger. Linux keeps its layout-aware Right Alt snippet.

## T41.1 â€” Target, environment and toolchain

Observed on the build machine:

| Fact | Value |
|---|---|
| OS | Microsoft Windows 11 Pro, version 10.0.26300, 64-bit |
| Architecture | x86_64 |
| Session | Interactive console session, Explorer and the desktop shell present |
| Display | One virtual display reported at 1792Ã—1344 (no multi-monitor evidence yet) |
| Audio endpoints reported by Windows | One High Definition Audio device: `Speakers` and `Line In` endpoint present, OK. No physical microphone or Bluetooth headset is reported, so real speech capture/hot-plug evidence is not assumed. |
| Process privilege | Current user is a standard (non-elevated) desktop user; suitable for refusing-elevated-target tests, not for testing an intentionally elevated Scribe process. |
| Rust | rustc 1.99.1 (`58cf8f9c3`, 2026-10-13), default host `x86_64-pc-windows-msvc` |
| Active toolchain | `1.99-x86_64-pc-windows-msvc` |
| Build tooling | MSVC linker resolved by cargo; Python 3.14.7 available |
| Missing from PATH | CMake, Inno Setup `iscc`, GitHub CLI `gh`, Visual Studio `cl` directly (cargo still linked successfully) |
| GPUI stack | `gpui-pre`/`gpui-pre-windows`/`gpui-kit` dependencies check on the Windows target |

The reported CPU is a virtualised 13th Gen Intel Core i5-13600K with one logical
processor exposed. This is enough to compile and run a functional desktop
smoke, but it is not used as a performance benchmark and the display is not
treated as a multi-monitor proof. Bluetooth, a physical microphone, real audio
duplex and third-party media players have not been verified from this record.

Build feasibility was established first with `cargo check -p warp-scribe-core`
on the Windows host. That is compile/proof-of-toolchain evidence only. The
runtime proofs are recorded in the platform sections below as they are run.

## Decisions D1â€“D9 (proposed defaults used for implementation)

| ID | Working decision | State |
|---|---|---|
| D1 | Windows 11 x64 is the target baseline; no ARM64 or Windows 10 support claim in this slice. | **Owner accepted 2026-12-17.** Implementation targets Windows 11 x64. |
| D2 | Development/testing uses this real interactive Windows desktop; automated tests use fakes and scratch data only. | **Owner accepted 2026-12-17** after real-desktop validation. Remote CI and a separate clean VM were not executed here and are not claimed as evidence. |
| D3 | Partial hypotheses remain volatile overlay text. Final committed segments use guarded Unicode `SendInput`. No TSF/in-target preedit is promised; `live_preedit` is inert/overlay-only on Windows. | **Owner accepted 2026-12-17** after explanation. Implemented and covered by 32 Windows input unit tests plus live Notepad/Edge/Terminal engine proofs and owner-confirmed real-profile takes. |
| D4 | Warp Scribe runs unelevated. Elevated/UIPI targets, UAC/secure desktop and its own windows are never injection targets. Refusal copies the uncommitted remainder once to the clipboard; no synthetic paste chord or retry. | **Owner accepted 2026-12-17.** Fail-closed policy/token/Router fake tests pass; this acceptance does not claim an independently executed real elevated/UAC/lock-screen injection matrix. |
| D5 | Pause/resume best-effort only for Windows media sessions exposed reliably through SMTC. Unsupported/no-session players are left alone. Device/sink volume is never changed. | **Owner accepted 2026-12-17.** SMTC backend, fake-guard tests and an isolated real playing Edge session confirmed Playingâ†’Pausedâ†’Playing; volume was unavailable and untouched. Other third-party players are not claimed individually tested. |
| D6 | First slice uses a plain WinRT toast with no action, through the platform kit, plus tray/CLI Retry. Reliable toast-button activation is not claimed. | **Owner accepted 2026-12-17.** Fake-publisher tests pass, the real SystemNotifier advertised no action and the real WinRT publisher accepted one harmless plain notice; visual Action Center confirmation was not independently recorded. |
| D7 | First Windows artifacts are unsigned unless the owner supplies a signing certificate. Documentation must disclose SmartScreen/unverified publisher; no signing claim is made. | **Owner accepted 2026-12-17** for unsigned local artifacts. No release or signing identity was created; Authenticode remains NotSigned. |
| D8 | Portable ZIP always; optional per-user Inno Setup installer only when Inno Setup and a `.iss` are present. No admin requirement. | **Owner accepted 2026-12-17.** Real signed Inno Setup 6.7.3 compiled the per-user `.iss`; final installer silent install, installed GUI/CLI, quit and uninstall passed on this host (not a separate clean VM). Uninstall-only Inno Pascal cleanup removes the app-owned autostart value without creating it at install. Installer Authenticode remains unsigned (D7). |
| D9 | Shared CLI names, exit codes and JSON stay stable. Linux-only `addon` commands on Windows return a clear unsupported failure (`--json` reports `supported: false`); `addon --help` succeeds and explains the Linux-only boundary. No Hyprland/fcitx5 setup commands are advertised as working on Windows. | **Owner accepted 2026-12-17.** Verified with real Windows CLI binary/tests; Windows-specific help describes Win32 clipboard, guarded Unicode insertion and SMTC honestly. |

Release numbering, tags, suite pins, public GitHub releases and combined suite
releases remain separately owner-gated. No public release is performed by the
implementation work recorded here.

## Chosen architecture

- **One headless core, cfg-selected backends.** Settings, history/usage,
  provider/session state machine, router and recovery stay shared. Linux-only
  D-Bus/zbus, PipeWire child, MPRIS, notify-send, fcitx5 and Wayland code is
  compiled only on Linux/Unix; Windows code lives behind `cfg(windows)` and the
  `windows` crate or existing MIT platform-kit helpers. No fork of provider or
  transcript semantics is introduced.
- **Private data and key at rest.** Data remains under
  `%USERPROFILE%\.warp\scribe`, resolved from `USERPROFILE` before any POSIX
  `HOME` fallback. Private directories/files receive a protected owner-only
  DACL. The API key is stored as a current-user DPAPI blob with application
  entropy; a foreign/corrupt blob fails closed and plaintext is never written to
  disk, logs or error strings. Settings/history are not imported from
  `omarchy-scribe`; the no-import rule is unchanged.
- **Audio.** `audio_windows` implements the existing `SoundSource` /
  `CaptureBackend` seams with WASAPI. Formats are converted to the same 16 kHz
  mono PCM16 used by the session/provider/spool. Device loss, bounded stop and
  maximum-take duration are handled without retaining successful audio.
- **Input/focus/clipboard.** `windows_input` owns the non-consuming low-level
  Right Alt hook, Win32 target policy, `SendInput` Unicode commit, focus/UIPI
  verification and Win32 text clipboard. A clean physical Right Alt press that
  stays solo for 350 ms makes hold mode emit `Start`; release then emits `Stop`
  once. A clean solo release **before** 350 ms is treated as a tap and emits
  one `Toggle`, so a quick press is not silently ignored; holding remains
  push-to-talk and a second tap toggles the active take off. Any other
  key/modifier already held or pressed before the threshold cancels until
  release, and a chorded release never emits the tap. If a chord key arrives
  after a hold has started, dictation stops immediately. This deliberately
  trades away the promise that a very slow AltGr chord is never noticed:
  without swallowing Right Alt there is no way to wait indefinitely and still
  offer hold-to-talk. The hook always passes the key through and ignores
  injected events. Explicit toggle mode emits one `Toggle` on any clean Right
  Alt release; chords do not toggle. The shared
  `Router` still owns live/deferred/fallback decisions. Partials never write
  in-target preedit. Tokens are opaque, bound to one admitted HWND/process, and
  every observed target change invalidates them. A final Unicode commit
  re-observes the target immediately before `SendInput`; there remains the
  unavoidable user-mode race between that query and OS dispatch. No synthetic
  paste/restore chord exists; clipboard copy is `CF_UNICODETEXT` only.
- **Media, cues and toasts.** `media_windows` maps reliable SMTC sessions onto
  the existing ticket backend. Cue playback uses Windows WAV playback and
  toasts use the suite kit's WinRT notification path. Bodies remain bounded
  generic sentences, never transcripts/keys/window or track titles.
- **Lifecycle and CLI.** The existing kernel file lock and token-authenticated
  loopback door remain the single-instance/IPC primitives. `warp-scribe.exe` is
  the GUI-subsystem tray host; `warp-scribe-cli.exe` stays console. Autostart
  is one per-user `HKCU\...\Run` value pointing at the installed GUI with
  `--background`. Closing the main window follows `close_to_tray`; only explicit
  quit stops capture, releases media, unpublishes IPC/lock/tray and exits.
- **GPUI plus app-owned Win32 where required.** GPUI renders the existing
  views. Native Windows styling/placement supplies the non-activating topmost
  click-through overlay and a real `Shell_NotifyIconW` notification-area tray
  with Explorer-restart re-registration. Windows onboarding replaces the
  fcitx5/Hyprland/systemd steps with built-in input, microphone/privacy,
  background and autostart guidance and never asks for Linux installation.

## Evidence ledger

This ledger distinguishes performed checks from pending owner-assisted work.
Commands/results are appended as the implementation gates are executed.

| Area | Automated evidence | Live/owner evidence |
|---|---|---|
| Toolchain/core dependency check | `cargo check -p warp-scribe --bins` on Windows x64 compiled both `warp-scribe` and `warp-scribe-cli` targets (root integration pass); final clippy/gates recorded below | n/a |
| ACL/DPAPI key storage and no-import | `cargo test -p warp-scribe-core --tests` after the live Notepad/WASAPI/SMTC/cue/toast probes: 437 passed, 0 failed, 7 ignored across 23 suites (123 lib passed, 1 ignored live hook lifecycle; 314 integration passed, 6 ignored opt-in live probes). Includes real temp-file SDDL/has_owner_only_acl tests, DPAPI ciphertext/tamper round trip, key-store ACL/no-plaintext, owner-only spool/history/settings/recovery/marker checks; settings 29, history 13, recovery 18 including two Windows delete-lock cleanup-failure cases, audio_spool 9. Core library/tests clippy `-D warnings --no-deps` passed. | Installed-profile `icacls` and a second Windows user's DPAPI refusal remain owner-assisted. |
| WASAPI capture/resampling | `cargo test -p warp-scribe-core --lib audio_windows`: 21 passed (pure converter/resampler/chunker plus fake worker lifecycle tests); automated tests never open hardware. | `tests/windows_live_probe.rs` opt-in live WASAPI test passed on the host's default console capture endpoint (`Line In (High Definition Audio Device)`): readiness was Ready, the real default endpoint produced **14 complete 1600-sample PCM16 chunks = 22,400 samples** during the bounded 1.5 s session, and stop/completion finished; samples were shape-checked and dropped, neither retained nor logged. Audibility/real physical speech, mute/privacy denial, unplug/hot-plug, Bluetooth and device-loss/recovery matrix remain owner-assisted. |
| Right Alt/AltGr + Unicode + focus guard | `--lib windows_input`: 32 passed, 1 ignored (`right_alt_hook_starts_and_stops_cleanly`, live lifecycle only, not run). Fake matrices cover hold/tap/toggle/repeat/AltGr cancellation, chord-after-start stop, injected ignore, Turkish/surrogate UTF-16 chunks, partial-batch cleanup without resend, stale token/focus/own/elevated/higher-integrity/protected/session/UIAccess refusal, live-partials-overlay-only and clipboard-refusal Router behavior. Post-audit policy now refuses elevated and UIAccess targets unconditionally, even if Scribe were mistakenly launched elevated. A real foreground Notepad probe then found and drove a fix for rich-edit burst corruption; final production Unicode pacing reproduces the full mixed sample exactly 5/5 (below). | Real foreground engine proofs below: Notepad exact 5/5, isolated Edge textarea exact, disposable Windows Terminal executed a command, classic WinForms edit exact. Physical Right Alt/AltGr key presses/hook state transitions, real elevated/UAC/secure-desktop/UIPI refusal and real clipboard targets remain owner-assisted. |
| SMTC/cues/toasts | `--lib tones` 6 passed, `--test tones` 6 passed; `--lib notify` 5 passed, `--test notify` 7 passed; `--lib media` 6 passed, `--test media` 21 passed. Covers mapping/privacy/fake seams; automated tests never show a toast or emit sound. | Opt-in real probes passed: SMTC enumerated a playing isolated Edge session and drove observed `Playing -> Paused -> Playing`; `PlaySoundW(SND_SYNC)` accepted all three real generated cues plus the quiet path; `SystemNotifier::new` advertised no action and its fixed plain notice returned `Dismissed` from the WinRT publisher. Human audibility, Action Center visual confirmation and other third-party players remain owner checks (details below). |
| Tray/overlay/DPI/multi-monitor | App lib tests passed 62 total including Windows tray model/tooltip/icon-handle tests (targeted `--lib tray`: 13 passed) and overlay Windows style/placement/math options tests (targeted overlay run: 23 lib tests passed; surfaces overlay-named tests also passed on Windows test backend). Exact GPUI HWND via `raw-window-handle`; native `Shell_NotifyIconW`/topmost layered styles compile. | No automated test calls Shell_NotifyIconW or creates a real styled HWND. Real tray/left-right click/Explorer restart, transparent per-pixel card, click-through across full rect, non-activation, taskbar/multi-monitor/mixed-DPI remain owner-assisted. |
| Windows UI/onboarding | App library unit tests: 62 passed; `windows_` subset 14 passed. Covers Finish requiring key + ready platform (no addon/snippet), honest TXT/captions, capture readiness mapping, addon not-applicable and Injection labels. App lib/bins clippy `-D warnings --no-deps` passed after root CLI cleanup. | Headless only; real first-run/autostart/microphone guidance on an installed exe pending. |
| Lifecycle/autostart/CLI | Core control integration 23 passed including stale-endpoint mapping (Winsock connect `TimedOut` on a stale loopback port reports NotRunning); app `cli_client_probe` 7 passed including a Windows-only unsupported-addon binary test; `version_probe` 2 passed. Real release `warp-scribe-cli.exe --version` printed `Warp Scribe 0.1.42 (b34792f) Â· windows-port`; real `addon status --json` exited 1 with `{ok:false,supported:false,...}`; `addon --help` exited 0. | Release `--background` live launch kept one process, logged hook start + `Shell_NotifyIconW` icon registration, CLI `status --json` returned idle/live capability, second normal launch exited 0 and was forwarded to open the window, CLI `quit` exited cleanly and removed IPC files while retaining the lock diagnostic. Normal visible release launch opened the real Windows onboarding window (archived redacted screenshot). Installed GUI launched in background from its installed path, created exact `HKCU\...\Run\WarpScribe` quoted installed exe + `--background`, and installed CLI status/quit worked. This machine has only a fresh temp profile/no key, so real physical dictation/take, Explorer restart, sign-in reboot and multi-user matrix remain owner-assisted. |
| Packaging/release | Implementation was developed and tested on Windows x64. Development snapshots were stamped 0.1.42. The normal feature-commit hook bumped the app to 0.1.43; a subsequent concurrent user commit `ab2d8df` added `docs/ideas` and its normal hook bumped the app to **0.1.44**. Final artifacts were built from HEAD `ab2d8df` at **0.1.44** (suite **0.2.198**): `dist/warp-scribe-0.1.44-windows-x64.zip` (15,117,240 bytes) and `dist/warp-scribe-0.1.44-setup-x64.exe` (11,918,635 bytes). ZIP entries are GUI+CLI exes, LICENSE, NOTICE, README.txt, icon; extracted CLI prints `Warp Scribe 0.1.44 (ab2d8df) · windows-port`; PE subsystem GUI=2/CLI=3 on the same binaries. SHA256SUMS matches both: ZIP `0c047ae76e4a6f07350caae5f576c74ea79c75c76c2b4a3b83c64e966eb52077`; installer `6a4a0e1ef2806698a15bde24b73b68eb14321e335341a4fa864f73fdbcfe3e3f`. Signed local Inno Setup 6.7.3 compiled the `.iss`; final installer ProductVersion is 0.1.44. Fake-iscc/fake-binary negative paths, clean-process suite dry-run and Windows suite regression tests passed; app `windows_packaging_probe` invariants pass. | Final 0.1.44 installer silently installed for the current user (Authenticode NotSigned per D7): installed GUI hash matched the final stage, ProductVersion was 0.1.44, installed GUI/CLI launched and quit cleanly, install created no autostart value, installed GUI created exact installed-exe `--background`, and real uninstaller removed files, shortcut, uninstall registration and that value. Current-host install/uninstall passed; a separate clean VM and public release were not performed. No tag, push, public asset, signing identity or suite pin. |

## Limits and non-claims

- This ADR does not claim Windows support is released, signed, accepted by the
  owner, or published as a suite pin.
- Headless/fake tests cannot prove global hook behavior in real applications,
  UIPI edge cases, hardware capture, toast visibility or visual
  transparency/click-through. Those remain explicit owner-assisted checks.
- The exact Windows trigger threshold and behavior under rapid AltGr + key
  sequences are documented with the input implementation and must be verified
  on the real desktop before release acceptance.
- Linux v0.1 behavior remains the released baseline. Shared edits must keep the
  Linux fcitx5/MPRIS/XDG paths and their gates intact; Linux verification on
  this Windows host alone is not represented as an executed Linux CI run.

## T45.3 security/privacy audit follow-up

A read-only static audit reviewed the Windows source, manifests, packaging and
docs. It found four actionable issues plus low-severity wording/packaging gaps;
the source fixes below were made and the Rust gates re-run:

- **High â€” predictable IPC bearer:** the former `random_token` fell back to a
  clock/PID-seeded xorshift when `/dev/urandom` was absent (normal on Windows).
  Windows now calls the OS `BCryptGenRandom` system-preferred CSPRNG; Unix reads
  `/dev/urandom`; any failure returns an error and core startup refuses to
  publish the endpoint. There is no predictable fallback. The 32-byte hex token
  remains private ACL-protected and comparisons stay time-safe.
- **Medium â€” elevation guard:** target policy now refuses elevated and UIAccess
  targets unconditionally, even if the sender itself were elevated/UIAccess,
  matching D4's absolute wording instead of only protecting the normal run.
- **Medium â€” cleanup failures:** retry now reports an empty take whose WAV
  cannot be removed as a failed cleanup while leaving it retryable/visible; a
  delivered retry whose WAV cannot be removed remains a delivery success with a
  non-secret warning that it is finished/non-retryable and left only for
  pruning/manual removal. Session cancel keeps `spool_path` and logs a safe
  warning when deletion fails rather than hiding a surviving completed WAV.
  Two Windows tests hold a delete-denying handle to force real `remove_file`
  failures and assert both outcomes/messages.
- **Low â€” untrusted remote text in logs/toasts:** handshake rejection bodies
  now have control characters flattened/collapsed before redaction/truncation;
  notification bodies strip control characters as well as newlines; the
  controller's stop log uses the same line flattening. The handshake test
  injects newline, tab and NUL into a rejected response and asserts no control
  character reaches the error; the notification test likewise covers NUL, ESC
  and BEL.
  Printable server text is still redacted/bounded (needed for the tested
  model-fallback phrase), not treated as a trusted local sentence.
- **Low â€” inaccurate wording/help:** doctor says it never prints or logs the
  key and no longer claims it never decrypts it in memory. Windows CLI help
  now describes Win32 clipboard, guarded Unicode insertion, SMTC and the
  Linux-only addon boundary.
- **Low â€” suite local staging:** `scripts/build/build.ps1` now copies root
  LICENSE/NOTICE beside executables when present and requires Warp Scribe's
  LICENSE, NOTICE, icon and README; the Inno script requires the same four files
  instead of skipping missing notices.

## Live T41.2 probe: Notepad burst corruption found and fixed

The automated fake-backend tests could not observe target-side input handling.
An explicit opt-in probe (`crates/warp-scribe-core/tests/windows_live_probe.rs`,
`#[ignore]`) was added and run against a freshly launched, clean, disposable
Windows 11 Notepad window. It uses the real `WindowsInput::system()` target
probe, mints a focus token for foreground `notepad.exe`, and submits only fixed
sample text (no API key, real transcript, clipboard, or virtual-key chord).

- The first run passed the Rust injection call (Windows accepted every event)
  but reading the document back through UI Automation showed **silent
  target-side corruption**. For ASCII `ASCII abc XYZ 12345`, an early burst
  produced `ASCII abc 555555555`; the original mixed sample became `Warp `
  followed by repeated U+FE0F variation selectors. A second ground-truth target
  (a disposable classic WinForms multiline `TextBox`, read via `WM_GETTEXT`)
  received all 19 ASCII characters exactly, proving the `INPUT` layout and
  Unicode event values were correct and the problem was modern Notepad's
  rich-text handling of rapid synthetic Unicode input.
- Diagnostics on clean Notepad documents found that `SendInput` with one unit
  pair per call at 5 ms worked for ASCII, but mixed Turkish/CJK/emoji text
  still lost or changed scalars. 10 ms still dropped a CJK scalar once; 15 ms
  and 20 ms reproduced the complete sample exactly. `SendInput` returning the
  inserted event count therefore cannot be treated as proof that the final
  application committed the intended text.
- **Production fix:** `SendInputBackend::send_key_events` now submits one
  complete UTF-16 down/up pair per `SendInput` call with a 15 ms pause between
  units (`UNICODE_UNIT_PACING`). It still uses only `KEYEVENTF_UNICODE` /
  `KEYEVENTF_KEYUP`, no virtual keys or modifiers; a cleanup orphan key-up is
  submitted immediately. Chunk planning and partial-acceptance handling remain
  unchanged. A unit test guards the measured minimum pacing.
- **After the fix:** the public production path delivered the fixed sample
  `Warp Scribe Windows Unicode: merhaba dÃ¼nya â€” ÄŸÃ¼ÅŸiÃ¶Ã§ â€” æ—¥æœ¬èªž â€” ðŸŽ™ï¸` into
  Notepad exactly (63 UTF-16 code units, including Turkish letters, CJK and
  the microphone surrogate/emoji variation sequence) in **5/5 consecutive
  runs**; the paced production path also still delivered `ASCII abc XYZ 12345`
  exactly to the classic WinForms edit target. A full core test run after the
  change is 437 passed, 0 failed, 7 ignored once the separate WASAPI, SMTC,
  cue and toast live probes below are included; all live probes remain ignored
  and are not part of the automated gate.
- **Browser live probe:** an isolated Edge window (dedicated scratch profile,
  local disposable HTML file with an autofocused textarea) was brought
  foreground. The real engine saw `msedge.exe`, admitted the target, and
  delivered the same full mixed sample. Windows UI Automation read back one
  Edit value equal to the expected 63 UTF-16 units, including U+011F/U+00FC/
  U+015F/U+00F6/U+00E7, U+65E5/U+672C/U+8A9E and the U+D83C U+DF99 U+FE0F
  microphone sequence. No user Edge profile was targeted.
- **Terminal live probe:** a disposable `cmd.exe /k` window titled
  `WarpScribeTerminalProbe` was opened in Windows Terminal for the test only.
  The real engine admitted foreground `windowsterminal.exe` and committed the
  ASCII command `echo WARP_TERMINAL_OK>C:\Repos\terminal-proof.txt` followed by
  a U+000D carriage return using the same paced production backend. The
  command executed and the marker file contained exactly `WARP_TERMINAL_OK`.
  This proves printable Unicode key events and synthetic Enter reach a real
  terminal shell; the marker and disposable window were removed afterwards.
- **Trade-off:** commits are deliberately paced at roughly 15 ms per UTF-16
  unit, so a 100-unit insertion occupies the injection path for about 1.5
  seconds. The call is synchronous in the core worker; long recovered text
  will therefore delay other core work proportionally. This is slower than an
  unpaced burst but avoids silent corruption in the required Notepad target.
  Physical AltGr, the global Right Alt hook state changes and real
  elevated/UIPI/secure-desktop refusal were not exercised by these probes and
  remain owner-assisted. Edge/Terminal results cover the direct insertion
  engine with fixed sample text, not the complete dictation UI path.

### Live WASAPI capture probe

The host exposes `Line In (High Definition Audio Device)` as its default
console capture endpoint, so the actual production `WasapiSource::open` path
was exercised rather than stopping at fake-device tests. A second `#[ignore]`
test in `tests/windows_live_probe.rs` checks readiness, opens a bounded 1.5 s
session, accepts only complete 1600-sample vectors (100 ms, 16 kHz mono PCM16),
counts their lengths without inspecting signal content and drops each vector
immediately. Result: **14 complete chunks, 22,400 samples**, then normal
bounded completion/stop; no file, log, notification or network call receives
audio. This proves COM/WASAPI endpoint activation, event delivery, format
conversion and live PCM chunk production on this machine. It does not prove
audible/real-speech quality, hot-plug/Bluetooth, mute/privacy denial or
recovery after a mid-take device loss, which remain live owner checks.

### Live T41.3 probes: SMTC, cues and plain toast

Three further `#[ignore]` tests in `tests/windows_live_probe.rs` exercise the
production Windows output/control backends. They use only disposable or fixed
probe content and were run explicitly; automated gates still skip them.

- **SMTC pause/resume:** an isolated Edge process with its own scratch profile
  loaded a loopback-served, muted (`volume=0`) synthetic audio element. A web
  player must be foreground/active for Chromium to fetch the media here, and it
  must report Media Session playback-state changes: a page that permanently
  forced `navigator.mediaSession.playbackState = "playing"` made Windows keep
  reporting `Playing` after the element really paused. That was a probe-page
  artifact, not a product fix. With the page updating `playing`/`paused` from
  the element's own events, the real `Mpris`/SMTC backend enumerated
  `identity=MSEdge`, `bus=MSEdge`, `playback=Playing`, `can_pause=true`,
  `volume=None`. `Backend::pause("MSEdge")` returned true and the backend then
  observed `Playback::Paused` (the paused provider exposed `can_pause=false`,
  as Pause was replaced by Play). `Backend::play("MSEdge")` returned true and
  the backend observed `Playback::Playing` again; Edge's actual element changed
  `paused=true -> false`. `set_volume` returned false and no system volume was
  touched. The private track title was never printed by the probe. The test can
  recover a session left paused by an interrupted run and returned passed. No
  production backend code changed for this probe. Other players (Spotify,
  native music/video apps), unsupported-control/paused-then-closed edge cases
  and actual speaker sound from the media remain owner checks.
- **Cues:** the real `TonePlayer::at(scratch, enabled, Arc<SystemPlayback>)`
  generated private scratch WAVs and invoked blocking
  `PlaySoundW(SND_FILENAME | SND_NODEFAULT | SND_SYNC)` for each real `Cue`.
  Start, Stop and Error were all accepted (non-fatal `Ok`), the three
  synchronous calls together took about 652 ms, the quiet path accepted Start
  as well, and `warning_count` stayed zero. The scratch cache was removed.
  This proves the generated WAVs, cache, worker and real Windows output API
  succeed on this host; human audibility/volume and behavior with no output
  device or a wedged driver are not instrumented and remain owner checks.
- **Notification:** `SystemNotifier::new()` returned `actions_supported=false`.
  `Request::notice` with fixed text `Warp Scribe Windows notification probe:
  plain information only. No real transcript or key.` was passed to the real
  WinRT publisher; `notify` returned `Ok(Outcome::Dismissed)` in about 50 ms,
  meaning the publisher accepted one plain toast and advertised no Retry
  action. This is API acceptance, not a screenshot of Action Center or proof
  that Do Not Disturb/notification policy presented it visibly; visual
  visibility and actionless click behavior remain owner checks.

### Physical Right Alt diagnosis and quick-tap fallback

The owner reported that physical Right Alt appeared not to work. The original
running release log was flushed by a graceful `quit`: it showed the hook and
tray had registered but no emitted Right Alt trigger. A temporary
scratch-profile debug build then logged raw physical Right Alt events (only
this trigger key, never other typed keys) while the owner pressed the real
key. Two long holds produced:

- `vk=165` (`VK_RMENU`), `scan=56`, `flags=33`, `injected=false`,
  `async_rmenu_down=false`, `ctrl_down=false`, pressed -> `Pending`.
- `Start` emitted **357 ms** after the first press; release emitted `Stop` once.
- Second press: `Start` **366 ms** after press; release emitted `Stop` once.

This proves the physical keyboard, non-consuming hook installation, Right Alt
classification, modifier snapshot and hold timer worked end to end. The
scratch core entered `error` after Start because that diagnostic profile
intentionally had no API key; no real transcription was claimed there. The
original release log's lack of a trigger alongside these successful long holds
points to the old hold mode discarding clean releases shorter than 350 ms:
a normal quick press appeared completely dead.

To remove that dead-tap UX without weakening AltGr protection,
`RightAltMachine` now emits exactly one `Toggle` when a clean solo press is
released during `Pending` (before the hold threshold), in hold mode as well as
explicit toggle mode. At/after 350 ms hold mode still emits `Start` then
`Stop`; chorded presses remain in `Chord` and emit nothing. Injected events
are still ignored. A unit test covers the quick clean tap, duplicate key-up,
late ticks, and the existing matrices cover long holds, chords, repeats and
shutdown. The emitted trigger signal and timer-arm failure remain INFO/WARN;
raw Right Alt metadata is DEBUG-only and no other key's identity is logged.

After rebuilding the diagnostic app, the owner tested the new path with the
same physical keyboard. Two quick clean taps produced `Toggle` at
`03:04:47.661` and `03:04:47.939`; each was followed by the host's
`tray requested toggle`. A further long hold on this updated build emitted
`Start` at `03:02:31.581` and `Stop` on release at `03:02:33.184`. Thus both
quick-tap toggling and press-to-talk were confirmed on real hardware, not
only by the pure state-machine tests. The scratch core still reported the
expected missing-key `error` because that diagnostic profile had no
credentials; live transcription/insertion with the real profile is the next
owner check after installing the rebuilt package.

**Owner confirmation on the rebuilt release:** the owner then ran the updated
extracted release with their real profile and reported that it works. The
running app's status (inspected without printing transcript content) was
`phase=idle`, `last_error=null`, `last_outcome=committed`,
`retry_available=false`, with a committed transcript present. The real log
showed physical Right Alt `Start` -> host `tray requested start` -> core
`recording` -> overlay shown -> physical `Stop` -> core `idle` -> overlay
hidden. This is owner-confirmed end-to-end physical trigger, real capture,
provider, and insertion on the fixed package. During these shows the GPUI
platform also logged its existing non-fatal `handling move` / `handling
resize` `RefCell already borrowed` diagnostics (ten pairs in the inspected
tail); they did not prevent the successful takes, but the log noise remains a
known residual to clean up or verify further against interactive overlay
behaviour.

### Real Inno Setup build, per-user install and uninstall follow-up

The compiler was not on PATH, but the signed Inno Setup 6.7.3 command-line
compiler is installed at `%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe`
(Authenticode valid, signer Pyrsys B.V.). Prepending only that directory to
PATH let the real `scripts/stage-release.ps1 -BinDir` compile the actual
per-user `.iss` against the final fixed Windows binaries. ISCC exited 0 in
about 7 seconds and wrote `warp-scribe-0.1.42-setup-x64.exe`; the script rewrote
SHA256SUMS over both artifacts. The installer's version resource reports
ProductName Warp Scribe, ProductVersion 0.1.42, Company Engin Kirmaci. Its
Authenticode is `NotSigned`, as D7 requires us to disclose, not conceal.

- **First real install/uninstall:** silent per-user setup exited 0 and logged
  `Installation process succeeded`. It installed both exes, LICENSE, NOTICE,
  README.txt, icon and `unins000.exe` under
  `%LOCALAPPDATA%\Programs\Warp Scribe`; installed file hashes matched the
  staged package. The Start Menu `.lnk` targeted the installed GUI with the
  installed directory as working directory; the unchecked desktop task created
  no desktop icon. HKCU Uninstall registered key
  `{38C4E2B5-E78B-47BE-8243-65CB710D75AA}_is1`, display name `Warp Scribe
  version 0.1.42`, publisher Engin Kirmaci, installed location, uninstaller and
  NoModify/NoRepair. Installed CLI printed `Warp Scribe 0.1.42 (b34792f) Â·
  windows-port`. Running the installed GUI with `--background` and a scratch
  profile created the exact per-user Run value
  `"C:\Users\engin\AppData\Local\Programs\Warp Scribe\warp-scribe.exe" --background`;
  installed CLI reported idle, a second normal launch exited 0 and forwarded
  open while the original stayed alive, and installed CLI quit exited cleanly.
  An explicitly enabled autostart correctly persisted after quit.
- **Gap found and fixed:** that first uninstaller cleanup test manually removed
  the Run value before uninstall, which would hide a dangling-autostart defect.
  The `.iss` initially had no uninstall cleanup. Adding a `[Registry]`
  `uninsdeletevalue` entry made the uninstaller remove the value but also
  created an unwanted value at install time. The final script instead uses an
  uninstall-only Inno Pascal `CurUninstallStepChanged` action: only for
  `usUninstall`, `RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run',
  'WarpScribe')`. It creates nothing at install and deletes no other value.
  `tests/windows_packaging_probe.rs` now asserts both per-user payload
  invariants and this uninstall-only behavior (2 passed).
- **Final artifact re-test:** reinstalling the rebuilt package exited 0 and a
  check immediately after installation found **no** Run\WarpScribe value.
  Launching installed GUI again created the exact installed exe +
  `--background` value; after graceful quit it remained. Running the real
  uninstaller silently while that value remained exited 0 and removed the
  installed directory, Start Menu group, uninstall registration **and the
  Run\WarpScribe value**; no manual registry deletion was done. Installer and
  uninstaller logs both reported success and no restart required. After the
  Right Alt quick-tap fix rebuilt both artifacts, this entire final-artifact
  install/installed-GUI/quit/uninstall check was repeated on the new installer:
  installed GUI hash matched the final stage, install created no Run value,
  installed GUI created the exact value, quit exited cleanly, and uninstall
  removed directory and Run value. The owner's original autostart value was
  then restored exactly. This is a
  current-user install/uninstall on the build host with fresh scratch app
  profiles, not a separate clean VM or reboot/sign-in test.
- **Final hashes/sizes:** portable ZIP 15,117,090 bytes,
  `93b96a7a492681027f60e00e2ff279f22ab41e83fe0d7218fc3ea6f884a4f327`;
  installer 11,912,763 bytes,
  `5cc2fa4f8ac558f246d485a18ed538399b515604c6ba184f845dcf68ead580ad`.
  All temporary install directories, shortcut/registration entries, logs,
  autostart values and probe profiles were cleaned up.

After the owner accepted the work, the app feature commit `711f388` and suite
commit `c7e3c583` were created through the normal version hooks, recording app
0.1.43 and suite 0.2.198. A concurrent user commit `ab2d8df` added the separate
local-engine idea document on top and its hook advanced the app to **0.1.44**;
that commit is preserved. Final Windows artifacts were therefore rebuilt from
HEAD `ab2d8df` at app 0.1.44 with implementation provenance including
`711f388`: portable ZIP **15,117,240 bytes**
(`0c047ae76e4a6f07350caae5f576c74ea79c75c76c2b4a3b83c64e966eb52077`), installer
**11,918,635 bytes**
(`6a4a0e1ef2806698a15bde24b73b68eb14321e335341a4fa864f73fdbcfe3e3f`).
The final 0.1.44 installer was installed silently, installed GUI hash and
ProductVersion 0.1.44 checked, installed GUI/CLI started and quit cleanly, and
the real uninstaller removed installed files, shortcut, registration and the
GUI-created autostart value. The final extracted release was launched in the
owner's real profile and reported idle. Superseded generated 0.1.42/0.1.43
dist artifacts were removed; earlier hashes above describe development
snapshots actually exercised during diagnosis, not the final deliverables.

### Live autostart toggle through the running release host

With a fresh scratch `USERPROFILE` and the final workspace release GUI running
in background, startup created the exact Run value
`"C:\Repos\warp-suite\.build\target\release\warp-scribe.exe" --background`.
Through the real CLI door, `settings set start_at_login false --json` exited 0
(`saved and applied`) and the Run value disappeared while the same GUI/core
remained alive. Setting it back to `true` exited 0 and recreated the exact
value; disabling again exited 0 and removed it; graceful `quit` then left no
Run value. This exercises live settings validation, host cache update,
production Windows autostart reconciliation and the per-user HKCU write/delete
on the real GUI process, not only the in-memory store. Clicking the checkbox
in the rendered Settings view, firewall/privacy-policy effects and actual
post-reboot sign-in launch remain owner-assisted daily-use checks. The scratch
profile was removed and no Run value or Warp Scribe process remained.
