# Selectable dictation shortcut — verification (2026-12-18)

This records the automated and manual checks for the selectable `shortcut`
setting. It is not a claim that every physical shortcut was exercised on both
desktops; the Windows hook cannot run on this Linux host and the owner's live
Hyprland config was neither edited nor reloaded.

## Automated coverage run here

- `cargo test --locked -p warp-scribe-core` — shortcut parser/validator,
  platform mappings, settings field/sanitize/validation tests, snippet golden
  tests, and all existing core tests pass.
- `cargo test --locked` — the full app suite passes, including
  `settings_shortcut_capture_validates_cancels_and_resets` (record, capture
  `ctrl-shift-space`, reject a bare `a` inline, Escape cancel, Reset to Right
  Alt, through the fake core seam).
- `lua examples/hyprland/test_warp_scribe.lua` — 65 checks, including a
  generated `CTRL + SHIFT + Space` custom variant: no Right Alt unbinds, two
  consuming hold binds (press/release), and no duplicate start/stop.
- `cargo fmt --all --check` and both crate Clippy gates with `-D warnings`.
- `cargo check --locked --target x86_64-pc-windows-gnu --all-targets` and
  `cargo clippy --locked --target x86_64-pc-windows-gnu --all-targets -- -D
  warnings` (current Rust toolchain) pass, compiling the Windows host/main and
  `windows_input.rs` including its pure state-machine tests. Those Windows
  tests are compiled, not executed, on this Linux host.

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
- On a real Windows desktop, restart the hook with a custom shortcut, hold
  `Ctrl+Shift+Space`/`F9`, verify Start/Stop and trigger consumption, verify
  AltGr typing while `right-alt` is selected, and check a system-reserved
  combination (for example a `Win+…` chord) is reported/handled safely.
