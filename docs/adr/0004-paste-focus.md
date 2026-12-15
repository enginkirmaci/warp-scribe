# ADR 0004 — Guarded no-input-context focus and paste fallback (T06)

Status: **prototype implemented; automated guard tests PASS; read-only protocol
discovery PASS; owner-assisted live matrix NOT RUN. Gate accepted as
clipboard-only for v0.1 by owner sign-off on 2026-12-15 (Option A).**

No blind paste is enabled by this change. The owner approved the clipboard-only
fallback for no-input-context and focus-loss cases (copy the text and say so);
the guarded paste prototype is **not** claimed as proven reliable and is not
called. T16 implements the clipboard-only route with
`PASTE_FALLBACK_ENABLED = false` and no synthetic key path; see “Gate decision —
owner sign-off”.

Date: 2026-12-15
Environment: Hyprland 0.57.2 (Lua config), Wayland session, fcitx5 5.1.24.
Files: `crates/warp-scribe-core/src/paste_fallback.rs`,
`crates/warp-scribe-core/tests/paste_fallback.rs`.

## What is implemented

The module is a self-contained seam with a pure core and a Wayland backend:

- **Target tracking** (`ToplevelTracker`): consumes foreign-toplevel events
  (created, app_id, title, activated state, done, closed). Properties are
  committed atomically on the protocol's `done` event. The `activated` state
  bit (enum value 2) is decoded from the state byte array.
- **Own-window exclusion**: app-ids with prefix `warp-scribe`/`warp_scribe`
  and known Warp Scribe app ids are never targets. An active Warp Scribe
  window yields `OwnWindowActive` even if an external window is also reported
  active. A window with an empty app-id whose title starts with “Warp Scribe”
  is also refused. The host's app_id is `warp-scribe` (main window and
  overlay).
- **Terminal identification** by app-id (case-insensitive): Alacritty, kitty,
  foot, WezTerm, GNOME Terminal/Console, Konsole, XTerm/UXTerm/URxvt, st,
  Ghostty, Contour, Terminator, Tilix, elementary Terminal, Sakura, qterminal,
  terminology, Warp terminal, etc. Terminals get Ctrl+Shift+V; all other
  targets get Ctrl+V. Unknown terminals are a documented limitation: they get
  Ctrl+V and may not paste (never a duplicate).
- **Target identity and focus epoch** (`PasteTarget`): capture at take start
  records the foreign-toplevel handle id, app-id, terminal classification,
  title (diagnostics only) and the tracker's monotonically increasing
  `focus_epoch`. Any activation change (including a move away and back to the
  same window) bumps the epoch. At paste time the target is verified again:
  handle, app-id, terminal classification and focus epoch must still match.
  A title change is allowed (terminal titles change constantly). A closed
  target, a changed focus/active window, ambiguous activation, no active
  target, or an own window all refuse the paste before any key event.
- **Pure guarded-paste seam**: `TargetProbe`, `KeyInjector`, `guarded_paste`,
  `capture_target`, `verify_active`, `chord_steps`, `missing_protocols`,
  `state_has_activated`. These are unit-testable without a compositor.
- **Wayland backend** (`WaylandPaste`): connects through `wayland-client`,
  binds `wl_seat`, `zwlr_foreign_toplevel_manager_v1` and
  `zwp_virtual_keyboard_manager_v1`, tracks toplevels, and on an approved
  paste creates a virtual keyboard, uploads an xkbcommon-generated `us` keymap
  (`XKB_V1`), re-checks the target after the keymap round trip, then sends one
  chord plan:
  `modifiers(depressed=Ctrl[|Shift])` → one `key(v, pressed)` (evdev code 47)
  → one `key(v, released)` → `modifiers(0)`.
  Modifier masks come from the compiled keymap (`Control`, `Shift` indices).
  The modifier-release and `destroy` requests are sent on every exit path
  after the keymap is installed; no stuck modifiers. The virtual keyboard is
  created per paste and destroyed afterwards.
- **Protocol absence**: `connect()` returns
  `WaylandUnavailable` or `ProtocolUnavailable(<interface name>)` before any
  injection when the session or a required global is missing. Missing
  protocol names are checked in a deterministic order (`wl_seat`,
  `zwlr_foreign_toplevel_manager_v1`,
  `zwp_virtual_keyboard_manager_v1`).
- **No Omarchy helper, `hyprctl`, Hyprland IPC or Hyprland socket** is used.
  The only interaction is the generic wlroots protocols over the Wayland
  display connection.

The wlroots virtual-keyboard protocol is not in
`wayland-protocols-wlr 0.3.12`; the minimal client interface descriptors and
proxies were generated from `wlr-virtual-keyboard-unstable-v1.xml`
(Hyprland's `protocols/virtual-keyboard-unstable-v1.xml`) and embedded in the
module. No manifest or dependency change was made.

### Guard limit

Wayland has no cross-client “check focus and inject atomically” API. The
addon's token check is the primary atomic guard; this fallback is best-effort:
it verifies the active toplevel after a round trip immediately before sending
key events, but a focus change between that last check and the compositor
processing the key event remains theoretically possible. That race is exactly
why this is a gate: the live matrix must show practical reliability before
production use, and the safe default remains clipboard-only if it does not.

## Protocol discovery (read-only)

`wayland-info` is not installed on this desktop; the module's ignored,
read-only discovery test is the equivalent:

```sh
cd /mnt/disk2/Developments/warp-scribe
cargo test --locked -p warp-scribe-core --test paste_fallback -- \
  --ignored live_protocol_discovery --nocapture
```

Observed on 2026-12-15 (only the required globals quoted; the full list also
included `wl_compositor v6`, `xdg_wm_base v7`, layer-shell, data-control,
screencopy and input-method-v2):

```text
wl_seat v9
zwlr_foreign_toplevel_manager_v1 v3
zwp_virtual_keyboard_manager_v1 v1
test live_protocol_discovery ... ok
```

This is read-only: the test binds nothing and sends no key events. It confirms
the generic wlroots foreign-toplevel and virtual-keyboard protocols are
advertised by this Hyprland 0.57.2 session, matching the plan's research.

## Automated tests (no compositor, no key injection)

```sh
cargo test --locked -p warp-scribe-core --test paste_fallback
cargo test --locked -p warp-scribe-core
cargo clippy --locked --all-targets -p warp-scribe-core -- -D warnings
```

Observed:

```text
running 17 tests
test result: ok. 15 passed; 0 failed; 2 ignored
```

The 15 automated tests cover:

- pending properties are invisible until `done`;
- no active window → `NoActiveTarget`;
- own window (app-id or empty-app-id title fallback) is never a target;
- own window becoming active after capture → `OwnWindowActive`, injector not
  called;
- focus moved to another external window between capture and paste →
  `TargetChanged`, injector not called (negative focus-moved test);
- focus moving away and back to the same window → epoch changed →
  `TargetChanged`, injector not called;
- title changes allowed; app-id changes rejected;
- closed target refused;
- ambiguous activation refused;
- terminal app-ids select Ctrl+Shift+V, non-terminals select Ctrl+V, exactly
  one injector call with the expected chord;
- injector failure is reported once and never retried;
- fake probe is consulted before the injector; own/none at paste refuse;
- `chord_steps` contains exactly one `v` press and one `v` release (keycode
  47), the correct Ctrl/Ctrl+Shift modifier mask, and a final modifier-zero
  step; no other keycode is ever in the plan;
- missing protocol names are reported individually, including an empty
  available list and an unrelated compositor-only list;
- foreign-toplevel state byte arrays decode `activated` (2) and ignore
  malformed trailing bytes.

At T06 time the then-current core suite (10 lib tests + audio_spool 17,
history 12, import 21, paste_fallback 15/2 ignored, provider_batch 18,
provider_live_smoke 1 ignored, provider_realtime 25, settings 32, usage 5)
passed, and clippy passed with `-D warnings`. That list is T06-time evidence
only: later cards added further targets (for example inject, fcitx,
addon_install and the session state machine) with their own evidence runs.

The two ignored tests are opt-in live checks only:

- `live_protocol_discovery` (read-only; run above);
- `live_guarded_paste_smoke` (injects a chord into the focused window; requires
  `WARP_SCRIBE_LIVE_PASTE=1`; never run by `cargo test` or CI).

## Owner-assisted live matrix — PENDING (not run)

These steps need the owner's real desktop, fcitx5 active, and a clipboard.
The agent did not inject keys into the live session. Do not write transcript
content into this ADR; use the fixed harmless sample:

```sh
printf 'Warp Scribe paste gate ✓' | wl-copy
```

For each target app, focus its text field, then run from another terminal (or
start it, focus the target during the initial delay, keep focus for the paste
delay):

```sh
cd /mnt/disk2/Developments/warp-scribe
WARP_SCRIBE_LIVE_PASTE=1 \
WARP_SCRIBE_LIVE_PASTE_CAPTURE_DELAY=5 \
WARP_SCRIBE_LIVE_PASTE_DELAY=2 \
cargo test --locked -p warp-scribe-core --test paste_fallback -- \
  --ignored live_guarded_paste_smoke --nocapture
```

The test prints the captured app_id/terminal/chord, injects once, and reports
`INJECTED` or `REFUSED`. It never prints window titles or text contents (only
app_id, terminal flag and chord). Expected observations:

| Target (focus at capture) | Expected chord | Exactly one insertion, correct Unicode | No stuck modifiers / fcitx+keymap still work | Refusal when focus moves during delay | Notes / differences |
|---|---|---|---|---|---|
| GTK4 Wayland entry | Ctrl+V | PENDING | PENDING | PENDING | |
| GTK4 XWayland entry | Ctrl+V | PENDING | PENDING | PENDING | XWayland caveat to record |
| Chromium (Wayland) textarea | Ctrl+V | PENDING | PENDING | PENDING | |
| Terminal (Alacritty, Wayland) | Ctrl+Shift+V | PENDING | PENDING | PENDING | terminal app-id heuristic |
| Terminal (XWayland) | Ctrl+Shift+V if app-id known, else Ctrl+V | PENDING | PENDING | PENDING | explicit limitation to record |
| Qt (qml6 TextInput, Wayland) | Ctrl+V | PENDING | PENDING | PENDING | |
| No-field window | — | — | — | — | if fcitx has no IC, clipboard-only until matrix passes |

Additional live checks:

1. **Focus moved (negative test):** during `WARP_SCRIBE_LIVE_PASTE_DELAY`,
   switch to another window. The test must print `REFUSED ... TargetChanged`
   and the observed destination field must be unchanged. No synthetic key
   should be observed anywhere.
2. **Own window active (negative test):** focus Warp Scribe's main window
   during the capture/paste delay. The test must print `REFUSED ...` with
   `OwnWindowActive` and must not paste into Warp Scribe or any other window.
3. **Stuck modifiers / keymap / fcitx health:** after each run, type normally,
   use fcitx5 to switch/input text (if configured), verify Ctrl/Shift are not
   stuck (plain typing, `xev`/text field shortcuts) and that fcitx5 still has
   its input contexts and keymap; check `fcitx5-remote`/existing input works.
4. **Clipboard keep/restore:** this T06 prototype only injects the chord and
   never writes the clipboard; the clipboard value must stay as set above.
   `keep`/`restore` policy belongs to T16 and is not implemented here; record
   whether the compositor's clipboard manager changed the value during the
   test.
5. **Repeated run:** run the positive case twice in a row; each run must insert
   exactly once (no duplicate fragment, no missing modifier release).
6. **fcitx5 inactive:** repeat one positive case with fcitx5 deactivated
   (`fcitx5-remote -c`, state 1) and with it active; record differences.
7. **Protocol-absence graceful failure:** with `WAYLAND_DISPLAY` unset in a
   scratch environment (or a compositor without the wlroots protocols),
   `WaylandPaste::connect` must return `WaylandUnavailable` or
   `ProtocolUnavailable(<name>)`; the automated protocol-name test covers the
   pure check. Record if the owner runs a live absence check.

Only after this matrix passes may T16 enable the paste helper on this route.
Regardless of T06 outcome, the fcitx5 focus-token path remains the primary
insertion path; this fallback is only for the no-input-context case and only
if approved.

## Gate decision — owner sign-off (2026-12-15)

Because the live matrix was not run, the gate was presented as not accepted as
reliable and no blind paste was enabled. **Owner decision (2026-12-15): Option A
approved — clipboard-only for no-input-context and focus-loss cases for v0.1.**
This accepts the safe fallback below; it does **not** accept the guarded paste
as proven. T16 (`crates/warp-scribe-core/src/inject.rs`) implements this
decision: `PASTE_FALLBACK_ENABLED = false`, the router never calls
`PasteSink::paste`, and the default `paste` port refuses with `paste_failed`
without sending any key chord. The options below are recorded for history and
for any future v0.2 decision.

**Option A (recommended default, no code-risk):** in `auto`/`deferred` without
a focused fcitx5 input context, and in `live` when the addon/focus is lost,
copy the remaining text to the clipboard and report “copied” honestly; never
send a synthetic chord. This matches the plan's clipboard-only fallback and
does not need T06 at all. The guarded paste helper stays compiled behind the
seam but is not called by the router (`T16` must not call it unless T06 is
approved). **Selected by the owner on 2026-12-15; implemented in T16.**

**Option B (conditional guarded paste):** keep the helper dark by default
(CLI/doctor reports it unavailable) and let the owner run the live matrix;
if every row passes without a single insertion defect, sign off on enabling
it for the verified app classes, still refusing on any focus/epoch change and
still falling back to copy. If any row fails, remove/disable the paste path
and use Option A.

**Option C (fail closed):** drop the guarded-paste path entirely for v0.1 and
document clipboard-only for no-context cases. (This wastes the verified
protocol availability but is the lowest-risk choice if the owner does not
want to validate synthetic key injection.)

Recommendation at decision time: Option A now, and only move to Option B if the
owner wants paste parity and runs the matrix; never approve a blind paste. The
owner selected Option A. No transcript/text content is stored in this ADR or in
test logs.

## Risks and limitations

- The guard is not atomic across clients (see “Guard limit”); focus can
  theoretically change between the final check and compositor key handling.
- With fcitx5 active, Hyprland's IME grab may route or consume virtual-keyboard
  key events; the live matrix must verify no-context behavior. This is the
  highest risk for this route and is not proven by the fake tests.
- xkbcommon is asked to compile the `us` layout for the virtual keyboard;
  no system keymap is changed. If xkbcommon cannot compile the keymap or
  Control/Shift modifier indices are invalid, connection fails with
  `KeymapUnavailable` and no keys are sent.
- XWayland clients may report a different/empty app-id; terminal detection and
  chord choice for XWayland are recorded live, not assumed.
- Terminal app-id list is a heuristic; unknown terminals receive Ctrl+V and
  may not paste. That is a failure to insert (never a duplicate/retarget).
- The clipboard itself is owned by T16's router; this module never sets or
  restores clipboard contents and never checks clipboard emptiness.
- Under Option A no synthetic paste is sent, so T16's `clipboard = restore`
  policy has no observable effect in v0.1: a no-context/focus-loss take copies
  the transcript and reports "copied" (keep semantics). The restore helpers are
  implemented and unit-tested for a future approved paste route (T25/T06 Option
  B).
- Virtual-keyboard injection is a compositor capability (wlroots protocol);
  compositors without it fail with `ProtocolUnavailable`. No `wtype`,
  `dotool`, `hyprctl`, Omarchy helper or Hyprland IPC is used.
- The prototype is not wired into the router and no production default
  enables it. The safe default for T16 is clipboard-only unless lead/owner
  accepts Option B after live evidence.

## Rollback

The change is isolated to `paste_fallback.rs` and its test (plus this ADR).
Revert those two files to remove the prototype; no store, config, service,
system file or owner desktop file was touched. Disabling the callers (T16)
is sufficient to fall back to clipboard-only.
