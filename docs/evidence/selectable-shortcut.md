# Selectable dictation shortcut — verification (2026-12-18, updated 2026-12-21)

This records the automated and manual checks for the selectable `shortcut`
setting and the Transcribing overlay animation. It is not a claim that every
physical shortcut was exercised on both desktops; Windows `RegisterHotKey`
cannot be exercised on this Linux host and the owner's live Hyprland config was
neither edited nor reloaded.

## 2026-12-21 change: Windows uses RegisterHotKey only

The Windows low-level `WH_KEYBOARD_LL` hook and its hold/tap/AltGr machinery
were removed. `windows_input.rs` now registers the selected shortcut with
`RegisterHotKey` (`MOD_NOREPEAT`) on a dedicated thread; each `WM_HOTKEY`
emits one toggle, so one press starts dictation and the next stops it. There
is no hold-to-talk, no trigger-key consumption by the app and no AltGr
handling on Windows. The Windows default is now `ctrl+shift+space`;
`right-alt` and Windows-key combinations are refused before registration and a
Win32 registration failure is shown in the Settings row. Linux keeps its
default `right-alt`, layout-aware snippet and hold binds.

## Automated coverage run here

- `cargo test --locked -p warp-scribe-core` — shortcut parser/validator,
  platform mappings, settings field/sanitize/validation tests, snippet golden
  tests, and all existing core tests pass.
- `cargo test --locked` — the full app suite passes, including
  `settings_shortcut_capture_validates_cancels_and_resets` (record, capture
  `ctrl-shift-space`, reject a bare `a` inline, Escape cancel, Reset to the
  platform default, through the fake core seam).
- `lua examples/hyprland/test_warp_scribe.lua` — 65 checks, including a
  generated `CTRL + SHIFT + Space` custom variant: no Right Alt unbinds, two
  consuming hold binds (press/release), and no duplicate start/stop.
- `cargo fmt --all --check` and both crate Clippy gates with `-D warnings`.
- `cargo check --locked --target x86_64-pc-windows-gnu --all-targets` and
  `cargo clippy --locked --target x86_64-pc-windows-gnu --all-targets -- -D
  warnings` (current Rust toolchain) pass, compiling the Windows host/main and
  `windows_input.rs` including its `RegisterHotKey` argument/refusal tests.
  Those Windows tests are compiled, not executed, on this Linux host.

## Manual Linux checks (scratch HOME, release binary)

- Started the release app in a scratch HOME with the workspace's real Hyprland
  environment and changed the setting through the door:
  `settings set shortcut ctrl+shift+space`. The scratch app's generated
  `~/.warp/scribe/hyprland/warp-scribe.lua` contained
  `local custom_shortcut = "CTRL + SHIFT + Space" -- WARP_SCRIBE_SHORTCUT`;
  the log recorded `Hyprland snippet: Written`.
- Reset via `settings set shortcut right-alt`: the same generated line returned
  to `local custom_shortcut = "" -- WARP_SCRIBE_SHORTCUT`.
- `settings set shortcut a` was refused with the inline sentence about needing
  a modifier; the stored value stayed `right-alt`.
- Opened the Settings → General page from the scratch release app and visually
  confirmed the **Dictation shortcut** row, current `Right Alt` value,
  **Record shortcut**, **Reset to Right Alt**, and the Linux reload note.
- The headless GPUI probe exercised the real capture focus handler end to end;
  the desktop pointer/keyboard automation was not used as an acceptance check.

## Owner-assisted checks still open

- Reload Hyprland with the generated custom shortcut and hold it to dictate;
  verify the trigger key is consumed and modifiers behave, and that the
  default Right Alt/AltGr path still types layout characters after switching
  back.
- On a real Windows desktop, register a custom shortcut (for example
  `F9`), press it once to start and again to stop, verify AltGr/Right Alt
  still type normally, and check that a reserved combination shows the
  registration error in Settings. Confirm the setting restarts the registration
  while idle without an app restart.
- The old Right Alt/AltGr hook state-machine tests are gone with the hook; the
  owner-accepted Windows hold/tap evidence in ADR 0007 is historical.

## Transcribing overlay animation (2026-12-21)

- `src/overlay.rs` shows a separate five-dot pulsing animation
  (`scribe-overlay-transcribing`) in `palette::PURPLE_BRIGHT` while the phase
  is `Finalising` / `OverlayMode::Transcribing`, instead of the listening
  thirteen-band meter. The heading and microphone glyph use the same purple;
  batch mode's compact meter and glyph use a purple wave.
- `src/host.rs` drives the animation from a monotonic clock (ignoring audio
  levels), and `reduce_motion` freezes it on a static non-zero frame.
- Automated: `cargo test --locked --test surfaces_probe
  transcribing_has_a_separate_animated_dots_meter_and_respects_reduce_motion`
  passes (selectors, non-zero advancing frames, frozen reduce-motion frame);
  `overlay::tests::transcribing_uses_a_colour_distinct_from_the_listening_meter`
  passes. Full `cargo test --locked`, fmt and Clippy gates pass.
- Manual release check (installed 0.1.64, scratch HOME, real Whisper Medium
  model, fake capture): a live take stopped and entered `finalising`; the
  bottom-centre overlay showed the purple
  `Transcribing…` heading, purple glyph and five purple pulsing dots (not the
  listening bars) for the whole local finalisation, then returned to idle.
  The headless probe is the repeatable check.
