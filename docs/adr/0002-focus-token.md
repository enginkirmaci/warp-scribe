# ADR 0002 — Focus-token addon contract and commit/preedit matrix (T04)

Status: implementation and isolated automated tests PASS. Owner-assisted live
spot checks on the production app PASS on 2026-12-15 (see "Live spot checks");
the full multi-app matrix below is still **OWNER-ASSISTED PENDING**. No
transcript text is recorded here.

Date: 2026-12-15
Addon: `warp_scribe_commit`, `libwarp_scribe_commit.so`, object `/warp_scribe`,
interface `io.github.enginkirmaci.WarpScribe1`. Compile-time/run-time checked
against fcitx5 5.1.24 headers (5.1.x).

## API

The new addon keeps the old addon's unguarded methods for compatibility
(`CommitString(s) -> b`, `SetPreedit(s) -> b`) and adds:

| Method | Signature | Meaning |
|---|---|---|
| `Version` | `() -> s` | Addon version; configured from the app version (`../version.toml`, or an explicit `-DWARP_SCRIBE_VERSION` override), not a hard-coded old version. Added in T14 as the availability/identity probe. |
| `GetFocusToken` | `() -> s` | Opaque token for the focused input context; empty string when no context has focus. |
| `SetPreeditFor` | `(s token, s text) -> b` | If and only if `token` is the current focus-session token: set/replace **Warp Scribe's own** preedit on that context. Empty text clears it. |
| `CommitStringFor` | `(s token, s text) -> b` | If and only if `token` is current: clear Warp Scribe's preedit on that context, then insert `text` once. Empty text clears/no-ops and returns true. |

All methods run inside fcitx5's event loop, so the focus check and the
client operation are one atomic step from the caller's point of view.

### Token contract

A token is a decimal string for one **continuous focus session** on one
input context. The token state lives in
`addon/warp_scribe_commit_focus.h` (`warp_scribe::FocusTokens`) with no fcitx
headers, so the rules are unit-tested against a fake context.

- `GetFocusToken()` returns `""` when `mostRecentInputContext()` is null or
  `hasFocus()` is false.
- The same focused context keeps the same token while focus stays on it.
- A different focused context receives a new token. A previous token is never
  returned again (monotonic counter, no reuse).
- `InputContextFocusOut` and `InputContextDestroyed` clear the token when
  they belong to that context. Focus-out also clears Warp Scribe's own
  preedit on that context. Focus-out of an unrelated context disturbs
  nothing.
- Returning to a previously focused context gives a **fresh** token; the old
  token remains stale. This is deliberate: a focus change is always treated as
  a lost target, even if focus comes back to the same widget later.
- `SetPreeditFor` / `CommitStringFor` first resolve the currently focused
  context and compare its exact token string. Empty or stale tokens return
  `false` before any `inputPanel`, `update*` or `commitString` call, so no
  signal reaches any client and an existing preedit is not modified.
- Token strings are opaque capability handles for this local API, not a
  secret. They contain no pointer values or client data; only a sequence
  number.
- `Version` is a pure availability probe and mutates nothing. `GetFocusToken`
  reads the focused input context; when focus moved it may clear Warp Scribe's
  own stale preedit/token, but it never touches another client's preedit or
  commits text. An empty token means no focused input context.

### Preedit and commit rules

- Preedit ownership is tracked with
  `TrackableObjectReference<InputContext> preeditIc_`. Only that reference is
  cleared; another client/context and other addons' state are never touched.
- When the focused context supports `CapabilityFlag::Preedit`,
  `SetPreeditFor` uses `inputPanel().setClientPreedit()` + `updatePreedit()`;
  otherwise it uses `inputPanel().setPreedit()` + `updateUserInterface(InputPanel)`.
  Text is appended with `TextFormatFlag::Underline` and cursor at the byte
  length.
- `SetPreeditFor` replaces the preedit on the matching context only (repeated
  calls replace it). Empty text on the current token clears Warp Scribe's
  preedit and returns true.
- `CommitStringFor` clears Warp Scribe's preedit on that context first, then
  calls `ic->commitString(text)` for non-empty text. Thus the client sees the
  preedit removed before the commit; empty text commits nothing.
- `InputContextFocusOut` for a context that owns Warp Scribe's preedit clears
  it (both preedit update paths, matching the old addon) before the client
  loses the context. `InputContextDestroyed` drops the reference without
  dereferencing a destroyed context.
- A focus move never retargets: the new context does not have the old token,
  so both checked methods return false and touch nothing. The old preedit is
  cleared by focus-out (or, if a frontend focuses another context without a
  focus-out, on the next `GetFocusToken` when Warp Scribe still owns preedit
  on the old context).

The legacy unguarded `CommitString`/`SetPreedit` behavior is kept from the old
addon for compatibility; Warp Scribe's router must use the token-checked
methods. The old `/scribe` object is untouched and still answers
`io.github.omarchy.Scribe1`.

## Implementation files

- `addon/warp_scribe_commit.cpp` — D-Bus object and module.
- `addon/warp_scribe_commit_focus.h` — pure token state machine.
- `addon/tests/test_focus_tokens.cpp` — fake-context unit test.
- `addon/tests/test_addon_dbus.py` — isolated D-Bus contract test.
- `addon/tests/CMakeLists.txt` — CTest registration.

## T14 production addendum

- `addon/CMakeLists.txt` derives `project(... VERSION ...)` and
  `WARP_SCRIBE_ADDON_VERSION` from `../version.toml` (or an explicit
  `-DWARP_SCRIBE_VERSION=x.y.z` override) and configures
  `warp_scribe_commit.conf` from the template in the build directory; no
  hard-coded addon version remains. `check_conf_version.cmake` verifies the
  configured conf matches the app version and still names
  `libwarp_scribe_commit`.
- Default `cmake --install` stages the app payload layout
  `share/warp-scribe/{fcitx5/libwarp_scribe_commit.so,fcitx5/warp_scribe_commit.conf,LICENSE,NOTICE}`;
  the system fcitx5 directories are used only with the explicit
  `WARP_SCRIBE_ADDON_SYSTEM_INSTALL=ON` administrator fallback.
- `scripts/build-addon <bundle-root>` builds the addon target and stages the
  same payload under `<bundle-root>/share/warp-scribe/`. `app.toml`'s
  `linux_extra_build` declaration is lead-owned (not edited by this agent).
- Rebuilt with fcitx5 5.1.24 headers; `ctest` passes 3/3
  (`addon_focus_tokens`, `addon_conf_version`, `addon_dbus_fake_service`,
  the last now also checking `Version` equals the app-derived conf version).
  `ldd` shows only Fcitx5Core/Utils/Config — no GPUI or Rust link.

## Automated evidence

### Compile check (fcitx5 5.1.24 headers, 5.1.x)

```sh
cd /mnt/disk2/Developments/warp-scribe
cmake -S addon -B .build/addon -DCMAKE_BUILD_TYPE=Release
cmake --build .build/addon
```

Output:

```text
-- Configuring done
-- Generating done
[ 50%] Built target warp_scribe_commit
[ 75%] Building CXX object tests/CMakeFiles/test_focus_tokens.dir/test_focus_tokens.cpp.o
[100%] Linking CXX executable test_focus_tokens
[100%] Built target test_focus_tokens
```

The built library is `libwarp_scribe_commit.so`. The source
`addon/warp_scribe_commit.conf` is a version template; CMake configures it to
the build-dir file `.build/addon/warp_scribe_commit.conf` (the copy the tests,
`cmake --install` and `scripts/build-addon` use). `scripts/build-addon` stages
the library and the configured conf (and `LICENSE`/`NOTICE`) under a bundle
root's `share/warp-scribe/`; the version comes from `../version.toml` or
`-DWARP_SCRIBE_VERSION`.

### Fake/token unit test and isolated D-Bus contract test

```sh
ctest --test-dir .build/addon --output-on-failure
```

Historical T04-time result (before T14 added `addon_conf_version` and the
`Version` checks; kept as the T04 gate evidence):

```text
1/2 Test #1: addon_focus_tokens ...............   Passed    0.00 sec
2/2 Test #2: addon_dbus_fake_service ..........   Passed    5.67 sec

100% tests passed out of 2
```

Current T14 result (three CTest entries; app version derived from
`version.toml`):

```text
1/3 Test #1: addon_focus_tokens ...............   Passed    0.00 sec
2/3 Test #2: addon_conf_version ...............   Passed    0.00 sec
3/3 Test #3: addon_dbus_fake_service ..........   Passed    5.66 sec

100% tests passed out of 3
```

`addon_focus_tokens` uses a fake context object (no fcitx5 process) and checks:
empty token/context, stable token on the same focus, stale token rejection on
another context and after focus-out, a fresh token after focus-out/return,
never-reused tokens, unrelated focus-out, and same-address context
destruction/recreation.

`addon_dbus_fake_service` runs the real addon in an **isolated** fcitx5
5.1.24process on a private `dbus-daemon` with **no service directories**
(D-Bus activation disabled, so a system fcitx5 cannot silently answer) and
scratch `HOME`/`XDG`/`XDG_RUNTIME_DIR`. It creates fake input contexts via
fcitx5's `DBusFrontend` (`CreateInputContext`, `FocusIn`, `FocusOut`,
`SetCapability`, `DestroyIC`) and observes the client-side D-Bus signals
`UpdateFormattedPreedit`, `CommitString` and `NotifyFocusOut`. The current
(T14) test passes **82 checks**; the T04-time run reported 79 before the
`Version`/conf assertions were added. It checks:

- `/warp_scribe` exports `Version`, `GetFocusToken`, `SetPreeditFor`,
  `CommitStringFor`, `CommitString` and `SetPreedit`; `/scribe` still exports
  `io.github.omarchy.Scribe1`.
- `Version` equals the app-derived `Version` in the configured build-dir conf.
- No focus: `GetFocusToken()` is empty; all checked calls with `""` or `"1"`
  return false and emit no client signal.
- Current token: preedit is shown on the focused context, replaces only that
  context's Warp Scribe preedit, and emits nothing on the other context.
- Stale/modified/empty tokens while a preedit is active: every call is false
  and emits **no** signal (no preedit change, no commit, no retarget).
- Current-token commit: exactly one `CommitString` for the current context and
  an empty `UpdateFormattedPreedit` **before** it; the other context receives
  nothing.
- Empty-text `SetPreeditFor` clears own preedit; empty-text `CommitStringFor`
  returns true and touches nothing.
- Focus-out: own preedit is cleared (empty preedit signal) on that context,
  the token becomes stale, and later calls are false with no client signal.
- Focus move: the old context's token is rejected on the new context, the new
  context gets a new token, and no commit ever lands in the new field from the
  old token. Returning to the old context gives another fresh token and the
  earlier token remains stale.
- Destroyed context: its token is rejected and emits nothing.
- Old `scribe_commit` addon still commits to the focused context; new addon
  still works after an old-addon call.
- With the isolated fcitx5 controller deactivated (`Deactivate`), token and
  commit still work on the focused context; `Activate` restores it.

The test is CTest-registered and exits 77 (skip) if fcitx5, dbus-daemon or
the Python D-Bus bindings are unavailable. No owner service, session bus,
compositor, config or real application is used. All text used by tests is
fixed synthetic sample text.

## Live spot checks (2026-12-15, owner-assisted)

The production app ran with the installed user-local addon on the owner's
session (`/warp_scribe` and old `/scribe` both loaded). A Zenity GTK3 entry
with an input context received live committed text while the overlay was
shown; the active window remained the entry throughout. An Alacritty Wayland
terminal with a focused input context also received the live committed text
at the cursor (verified by flushing the terminal line with Enter; the line
matched the stored history entry). In an earlier terminal attempt the focus
moved during the take: the addon reported focus change, live typing stopped,
the remainder was copied to the clipboard instead of being inserted into a
different window, and no live text reached the terminal. The overlay stayed
non-focusing in all takes. The full matrix below (GTK4 Wayland/XWayland,
Chromium, Qt, no-field window, Right Alt held, fcitx inactive and old-addon
coexistence per app) remains pending and is not claimed.

## Owner-assisted live matrix — PENDING

These checks require the owner's fcitx5 service with the T03 drop-in installed
and `/warp_scribe` loaded (see ADR 0001), plus real application windows. They
were **not** run by the agent. Record each cell as PASS/FAIL/DIFF with a short
note; do not write transcript contents into the ADR, logs or tests (use fixed
harmless samples only).

### Setup and helper commands

```sh
# Confirm both objects on the owner's session bus (read-only):
busctl --user introspect org.fcitx.Fcitx5 /warp_scribe
busctl --user introspect org.fcitx.Fcitx5 /scribe

addon=io.github.enginkirmaci.WarpScribe1
token=$(busctl --user call org.fcitx.Fcitx5 /warp_scribe "$addon" GetFocusToken |
        sed -E 's/^s "(.*)"$/\1/')
busctl --user call org.fcitx.Fcitx5 /warp_scribe "$addon" SetPreeditFor ss "$token" "ornek preedit"
busctl --user call org.fcitx.Fcitx5 /warp_scribe "$addon" CommitStringFor ss "$token" "Ornek Türkçe English ✓"
busctl --user call org.fcitx.Fcitx5 /warp_scribe "$addon" CommitStringFor ss "stale-token" "must not land"
```

If `busctl` shows `s` replies without quotes in this version, extract the
token accordingly; the value is the decimal token string. Replace `"stale-token"`
with a token captured before changing focus. Do not run the commit commands
into a real document without owner awareness; use a scratch text field/window.

### Matrix rows

For each row, open the app/field, focus the field, then:
1. `GetFocusToken` → non-empty; repeat → same token.
2. `SetPreeditFor` → underlined/preedit text appears at the field; repeat with
   another sample → replaces only that field, no other window changes.
3. `CommitStringFor` → preedit disappears first, sample inserts exactly once
   with correct Unicode; no duplicate.
4. Switch focus to a different field/window, then call `CommitStringFor` with
   the old token → `false`, new field unchanged, no signal in either field.
5. Focus back and call `GetFocusToken` → a fresh token; old token still false.
6. `SetPreeditFor` then focus another window (focus-out) → old field's preedit
   clears; old token false.
7. Hold Right Alt physically (or use `dotool keydown rightalt` only as a manual
   test aid) and repeat a commit/Type while held → text arrives intact, no
   shortcut/menu fires, no keymap issue; release.
8. With fcitx inactive (`fcitx5-remote -c`, `fcitx5-remote -s` state 1),
   repeat `GetFocusToken`/`SetPreeditFor`/`CommitStringFor`; then
   `fcitx5-remote -o`.
9. Old addon: `/scribe` still introspects; doing one harmless old
   `CommitString` (or the old app, if still installed) still works and does
   not collide with `/warp_scribe`.

| App / field (owner fills) | Token non-empty + stable | Preedit replace (own field only) | Commit exact Unicode, once, clears preedit | Focus move rejects old token | Focus-out clears preedit | Held Right Alt | Notes / differences |
|---|---|---|---|---|---|---|---|
| GTK4 Wayland entry | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | |
| GTK4 XWayland entry | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | |
| Chromium (Wayland) textarea | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | |
| Terminal (Alacritty, Wayland) | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | |
| Qt (qml6 `TextInput`, Wayland) | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | |
| No-field window (e.g. Mission Center) | PENDING (expect empty) | PENDING (expect false) | PENDING (expect false) | n/a | n/a | n/a | |
| fcitx inactive state 1 | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | |
| Old `/scribe` still present | n/a | n/a | PENDING | n/a | n/a | n/a | |

Record the date/environment and per-row outputs next to this table, or in a
follow-up ADR addendum, when the owner runs it. Until then T04's live
acceptance is not claimed.

## Risks and notes

- Real toolkits differ in preedit support: the commit path is the guarantee;
  client preedit is best effort and clients without `CapabilityFlag::Preedit`
  use the input panel path. Terminals, XWayland, Qt and Chromium must be
  recorded honestly in the live matrix rather than assumed from the fake
  DBusFrontend contexts.
- `GetFocusToken` is only as current as fcitx5's focused input context. If a
  frontend does not send focus events, or an app has no fcitx5 input context,
  the token is empty and checked methods return false (the router must then
  copy, or use the separately gated T06 fallback).
- The D-Bus interface is on the user's session bus and has no caller
  authentication beyond that, like the old addon. Any session process can
  call it; tokens are not a security boundary.
- The token identifies a focus session, not a window title or application
  class; Warp Scribe's own windows must still be excluded by the router and
  the addon simply commits to the focused context.
- No owner Hyprland config, system directory, fcitx5 service or old addon file
  was modified for this card.

## Rollback

Disable/remove the addon via ADR 0001's rollback; the old `/scribe` addon and
its files are untouched. No schema or persistent state is created by T04.
