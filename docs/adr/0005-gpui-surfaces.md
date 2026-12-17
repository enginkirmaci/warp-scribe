# ADR 0005 — GPUI surfaces, tray and zero-window lifecycle (T07)

Status: accepted for the gate. The headless probes pass, the agent-run real
Hyprland checks below passed, and the T21 production host live spot-check was
owner-assisted on 2026-12-15 (live committed text in a Zenity GTK3 entry and
an Alacritty Wayland terminal, non-focusing overlay, focus-change clipboard
refusal, tray Start/Stop and clean quit). Pointer pass-through, multi-monitor
placement and raising an already-open window remain owner-assisted pending
steps (recorded at the end). Nothing here is claimed from headless tests alone
for focus, placement or the tray.

Date: 2026-12-15
Environment: Omarchy 4.6.1, Hyprland 0.57.2 (Lua config), single monitor
`DP-3` at 5120x2160 scale 1, Wayland session, Quickshell as the
StatusNotifier watcher/host, `fcitx5` untouched, `gpui-pre 0.3.11`,
`gpui-kit 0.9.0`, `ksni 0.3.9` (resolved from `ksni = "0.3"`), Rust 1.99.1.
Probe build: `warp-scribe 0.1.5` debug binary.

> **Superseded pin note (2026-12-17):** the stack pins and the synchronous
> open-window mechanism recorded in this ADR describe the T07 gate environment
> (`gpui-pre 0.3.11`, `gpui-kit 0.9.0`, Rust 1.99.1). The app has since
> migrated to official crates.io `gpui 0.3.0` / `gpui-kit 1.0.0` (kit tag
> `kits-v0.2.203`, Rust 1.100). `App::open_window` and
> `gpui_kit::open_window` now return an awaitable `Task<Result<..>>`; the host
> defers the request, awaits the task on a spawned foreground task, and
> revalidates stale/quit state before (and after) assigning the handle. The
> decisions below — raw `cx.open_window` for the overlay, deferring outside
> `host.update`, frame/close ordering — remain in force; only the "draws
> synchronously" mechanism changed.

## Context

T07 is a gate: the app's whole lifecycle rests on four surface claims that the
suite had not yet proven on the pinned GPUI:

- a normal GPUI main window;
- a non-focusing layer-shell overlay that appears and disappears per take;
- a StatusNotifierItem tray with left-click open and a menu on the real host;
- a process that survives its last window (`QuitMode::Explicit`), forwards a
  second normal launch's `open` and exits cleanly only on explicit quit.

The probe is throwaway. It lives in `src/{host,tray,overlay,door,instance}.rs`
plus `src/ui/window.rs`, is tested by `tests/surfaces_probe.rs` and
`tests/version_probe.rs`, and is replaced by the production tray/overlay host
in T21–T24. The `--version`/`-V` contract was preserved.

## Decisions and exact outcomes

### Main window

`main` uses `gpui_platform::application().with_quit_mode(QuitMode::Explicit)`,
runs `warpui_kit_core::bootstrap::init(cx, None, false, theme::apply_kit_theme)`
and opens the main window with `gpui_kit::open_window` (which mounts
`gpui_base::Root`). `WindowOptions` sets `app_id: "warp-scribe"`, title
`Warp Scribe`, a transparent titlebar and a centred 820x600 box. The window
carries the family palette/type and shared `controls::button`s. It is
deliberately minimal (probe state and probe verbs); History/Settings/About
land with T22.

### Layer-shell overlay

The overlay is a fresh window per take; layer-shell options are creation-time
in this GPUI and there is no hide API, so "done" is `window.remove_window()`
and the next take creates another window.

Exact options (`src/overlay.rs`):

- `WindowKind::LayerShell(LayerShellOptions { namespace: "warp-scribe-overlay",
  layer: Layer::Overlay, anchor: Anchor::BOTTOM, margin: Some((0, 0, 40, 0)),
  keyboard_interactivity: KeyboardInteractivity::None, ..Default })`
- `focus: false`, `window_background: Transparent`,
  `app_id: Some("warp-scribe")`, 480x96 bounds.
- No `cx.activate` anywhere in the overlay path. (GPUI's platform `activate`
  is itself a no-op on Linux in this snapshot: `gpui_linux::LinuxPlatform::
  activate` logs "activate is not implemented on Linux" and returns.)
- Immediately after creation the surface's input region is cleared with
  `Window::set_input_region(Some(&[]))`; on Wayland this creates an empty
  `wl_region`, commits it immediately and makes the surface receive no
  pointer input at all. `None` would mean the whole surface. This is
  source-verified and exercised (the call succeeds) but not yet pointer-tested
  by clicking through; see the owner steps.
- The T07 probe established that both `gpui_kit::open_window` (which mounts
  `base::Root`) and raw `cx.open_window` open the overlay and render it. The
  2026-12-16 owner UI review showed that the kit `base::Root` presentation
  paints an opaque background and border around the rounded card on a layer
  surface; production now uses raw `cx.open_window` (see the UI review
  addendum below).

**Hard GPUI constraint found:** `gpui_kit::open_window` draws the new view
synchronously, and both views read the `Host` entity in their first render.
Calling `open_window` from inside `host.update(...)` therefore panics with
"cannot read Host while it is already being updated". The probe schedules
window creation with `App::defer` from the host; deferred effects flush after
the entity lease ends, and the deferred callback opens the window and then
updates the host with the handle. T21/T22 must keep this ordering (or read a
different store entity from the view).

### Tray

`ksni 0.3.9` runs on a dedicated `warp-scribe-tray` thread with a
current-thread Tokio runtime. The GPUI thread never speaks D-Bus:

- the tray sends `AppEvent`s (left click, menu verbs) through a plain
  `std::sync::mpsc` channel; the host drains them on a 40 ms foreground pump
  using a `background_executor().timer` loop (this GPUI does not service
  cross-thread channel wakeups on foreground tasks);
- host state updates are queued on an unbounded Tokio channel and applied with
  `Handle::update` on the tray thread, so `Host::set_phase`/`set_detail` never
  await D-Bus or block the UI thread;
- `assume_sni_available(true)` is used so an early autostart start does not
  fail before the watcher is up; `Status::Active` because Quickshell hides
  `Passive` items;
- the tray id is `warp-scribe`, title `Warp Scribe`, category
  `ApplicationStatus`;
- `icon_pixmap` returns one 32x32 ARGB32 disc per phase (idle/listening/
  transcribing/error) with a five-bar voice mark; the real brand phase icons
  replace this in T23; `tool_tip` is `title: "Warp Scribe"`, description =
  phase + flat, whitespace-collapsed, ≤160-character detail;
- `activate` (left click) posts `AppEvent::Open`; the right-click menu is
  Open Warp Scribe, Show overlay, Hide overlay, separator, a disabled
  `Phase: <phase>` row, Advance phase (probe), separator, Quit. Quit posts
  `AppEvent::Quit` (the explicit quit path). Menu callbacks only send; they do
  no blocking work.

**Hard GPUI constraint found:** every task and observer holds a *weak* host
handle, and `--background` has no window holding a strong one. Without an
app-level strong reference GPUI releases the host entity at the end of the
`run` closure; the tray still registers (its D-Bus thread lives) but all
events are dropped and the pump exits. The probe fixes this with
`HostRetainer`, a GPUI global storing `Entity<Host>` for the app lifetime. A
probe test covers dropping the only local handle.

### Lifecycle, single instance and quit

- `QuitMode::Explicit` keeps the process and tray alive when the main window
  is removed. Window-produced and tray-produced `on_window_closed` callbacks
  only post `AppEvent::WindowClosed(WindowId)`; the pump clears the handle on
  the main thread outside any host lease, so a close triggered from inside a
  host update cannot re-enter the entity.
- A second normal launch reads `~/.warp/scribe/ipc.port` + `ipc.token`
  (0600), sends `{"token": ..., "cmd": "open"}` to the loopback door, gets an
  `ok` answer and exits without constructing a host. The door relays `open`
  to the GUI as `ForwardedOpen`; `ping` is answered on the door thread and a
  second `--background` launch only pings and exits without opening anything.
  `instance.lock` (kernel file lock) is the backstop when the door is not yet
  bound or is stale; a stale endpoint simply fails to connect and a fresh
  primary overwrites it.
- Explicit quit (`Host::quit`, reached from the tray Quit row or the main
  window's Quit button): removes the overlay, tells the tray thread to shut
  its D-Bus service down and waits at most 800 ms for that thread to join,
  stops the door (joins the accept loop and removes `ipc.port`/`ipc.token`
  only if they still describe this instance), then calls `App::quit`.
  `instance.lock` stays on disk; the kernel lock is released with the process.

### Paths, logs and probe hooks

Data folder `~/.warp/scribe` (door endpoint `ipc.port`, `ipc.token`,
`instance.lock`), logs `~/.warp/logs/warpscribe-*.log`. The probe adds
`--background` and the live-check-only `--probe-overlay-ms <ms>` (show the
overlay after 700 ms, hide it after `<ms>`); unknown args are ignored. The real
app's `--background` behavior is proven by the background launch below.

## Layer-shell-unavailable, X11 and multi-monitor behavior

- **Backend selection:** pinned `gpui-pre-linux 0.3.11` picks Wayland whenever
  `WAYLAND_DISPLAY` is non-empty, X11 only when it is unset and `DISPLAY` is
  set, otherwise headless. `OverlayPolicy::detect()` follows the same rule.
- **Wayland without `zwlr_layer_shell_v1`:** `gpui-pre-linux` returns
  `LayerShellNotSupportedError` from `open_window` when the global is absent.
  The host catches the error, records it in `overlay_error` and the main
  window row, logs it, and opens **no** substitute window. The tray and main
  window carry all state.
- **X11:** source check of the pinned `gpui-pre-linux/src/linux/x11/window.rs`:
  only `PopUp`, `Dialog`, `Floating` and `AnchoredPopup` are special-cased;
  `WindowKind::LayerShell` is silently ignored and becomes a normal managed
  window. A normal window can take keyboard focus, so the probe does **not**
  request layer-shell on X11; the overlay policy is disabled with the reason
  "not a Wayland session..." and the fallback is tray/main-window only.
  If an X11 overlay is later wanted, the only candidate in this GPUI is
  `WindowKind::PopUp` (X11 `override_redirect`, positioned bottom-centre by
  bounds, empty input region). That is a specification only: it was not
  implemented or tested (no X11 session was available for T07) and must be
  owner-checked before T24 relies on it.
- **Multi-monitor:** the gate desktop has one monitor, so multi-monitor
  behavior is not empirically verified. The layer-shell options pass
  `display_id: None`, so GPUI targets no explicit `wl_output` and the
  compositor chooses the output (Hyprland used the focused monitor; the
  measured box was on `DP-3`). GPUI 0.3.11 does expose
  `WindowOptions.display_id` and `PlatformDisplay::uuid()` (a stable id), so a
  future display setting can resolve a saved monitor to a `DisplayId` without
  any Hyprland IPC. Whether the default output follows the focused monitor
  with several monitors is open question 3 of the plan and stays for T24/owner
  on a multi-monitor machine; no Hyprland IPC/IPC-derived monitor choice is
  used.

## Evidence — headless probes (`cargo test --locked`)

- `src/` unit tests (15): door token/forward/ping/stale/replace/drop and
  instance lock; tray phase cycle, menu callbacks, activation, bounded
  tooltip, distinct ARGB32 phase icons; overlay options (layer-shell,
  keyboard `None`, transparent, bottom-only anchor, 480x96, `focus: false`),
  disabled-policy reason; launch parsing; window identity; version line.
- `tests/surfaces_probe.rs` (8, `#[gpui_kit::gpui::test]`): normal launch opens
  the real `MainWindow` (root and status card draw) and its close keeps the
  host/door alive; a second launch's door `open` reopens the window while a
  background `ping` opens nothing; the overlay opens as a second window, draws
  the real `OverlayView`, never duplicates, and hides without touching main;
  a disabled overlay policy creates no window and records its reason; a
  background launch has no window until an event; the host is retained for the
  app lifetime with no local handle; the probe overlay timer shows and hides
  it; tray events pump through and explicit quit stops the door and removes
  the endpoint.
- `tests/version_probe.rs` (2): `--version` and `-V` succeed and print the
  family line before creating `~/.warp` state or connecting a display; both
  binaries print the same line.
- Commands: `cargo build --locked --bins`, `cargo test --locked`,
  `rustfmt --edition 2024 --check` on the touched files and
  `cargo clippy --locked --all-targets -- -D warnings` — results in the T07
  report.

## Evidence — real Hyprland checks (agent-run, 2026-12-15)

Launch pattern (no Hyprland config, system directory or fcitx5 change; scratch
`HOME`):

```sh
hyprctl dispatch 'hl.dsp.exec_cmd("[workspace 97 silent; suppress_event activate activatefocus; no_initial_focus on; render_unfocused on] env HOME=/tmp/warp-scribe-probe-home /home/engin/.cache/warp-suite/target/debug/warp-scribe --background")'
```

The owner's focused window on workspace 2 was left alone during every
non-overlay step; `hyprctl -j activewindow` stayed on its address.

1. **Tray on the real SNI host.** The Quickshell watcher listed
   `org.kde.StatusNotifierItem-<pid>-1/StatusNotifierItem`. Reading its SNI
   properties: `Id=warp-scribe`, `Title=Warp Scribe`, `Status=Active`,
   `Category=ApplicationStatus`, `ItemIsMenu=false`,
   `ToolTip=('','...', 'Warp Scribe', 'Idle — No transcript yet')`. The
   `com.canonical.dbusmenu` layout had the seven rows in order (Open Warp
   Scribe, Show overlay, Hide overlay, separator, disabled `Phase: Idle`,
   Advance phase (probe), separator, Quit). Advancing the phase through the
   menu (item 6) changed the tooltip to `Listening — No transcript yet`,
   `Transcribing — No transcript yet`, `Error — No transcript yet`, and the
   `IconPixmap` sha256 changed at each step. No UI stall was observed; state
   updates are designed never to wait on D-Bus (channel queue + tray thread).
2. **Left click opens.** Invoking the SNI `Activate` method (what a host does
   for a left click) opened a window with `class=warp-scribe`,
   `title=Warp Scribe`, mapped on workspace 97 (hidden from the owner's
   workspace, `no_initial_focus`), address `0x556d8d223180`; the active
   window stayed on the owner's focused window.
3. **Close-to-tray.** Closing that window with `hypruse hypr close_window`
   removed only the client: the process stayed alive, the SNI item stayed
   registered, `ipc.port`/`ipc.token` stayed in place, and the log recorded
   `main window closed; keeping the process and tray alive`. It remained
   alive for over a minute until explicit quit.
4. **Second normal launch.** Running the binary with the same `HOME` (no
   `--background`) exited 0; the log recorded `forwarded open received from a
   second launch` then `main window opened`; the process list still held only
   the primary. Note: this first-time window and a later tray-open both opened
   on the owner's active workspace 2 and became active (Hyprland's inline
   exec rule was consumed by the first window of the process). They were
   closed immediately; this is recorded as the one visible-workspace touch of
   the live check and is why the typing pass below remains owner-assisted.
5. **Explicit quit.** Invoking the Quit menu row (dbusmenu `Event` id 8)
   exited the process to 0, unregistered the SNI item, and removed
   `ipc.port` and `ipc.token`; the log recorded
   `explicit quit: removing the overlay, stopping the door and the tray`.
   `instance.lock` remained as a file; the OS lock was released.
6. **Overlay show/hide and focus.** Running
   `--background --probe-overlay-ms 4000` (and 6000/12000) produced the
   overlay while no window existed. During the visible period
   `hyprctl -j layers` reported DP-3 level 3 (overlay),
   namespace `warp-scribe-overlay`, `x=2320 y=2024 w=480 h=96`:
   `x = (5120 - 480)/2` (horizontally centred) and
   `y = 2160 - 96 - 40` (bottom margin 40). `hyprctl -j activewindow` stayed
   on the owner's focused window before, during and after every sample; the layer disappeared at
   auto-hide and the log recorded `overlay shown ... (focus false, keyboard
   interactivity none)` and `overlay hidden (window removed)`. The same
   result followed the tray menu Show overlay / Hide overlay rows. A capture
   of the layer region showed the real card rendering ("Warp Scribe / Idle —
   overlay probe"), confirming `base::Root` works in a layer-shell window.
   `gpui_kit::open_window` is therefore sufficient for the overlay.
7. **Cleanup.** After every run: no `warp-scribe` process, no `warp-scribe`
   window in `hyprctl -j clients`, no `warp-scribe-overlay` layer, no
   `warp-scribe` SNI item. Scratch data folders were removed.

## T21 production host — owner-assisted live spot-check (2026-12-15)

The production T19/T20/T21 host was exercised with the owner on the same
Hyprland desktop (real app tray + core/door + fcitx5 addon + overlay). No
transcript content and no key is recorded here or in the logs.

- **Live insertion:** a Zenity GTK3 entry and an Alacritty Wayland terminal
  both received live committed text at the cursor through the Warp Scribe
  fcitx5 addon.
- **Overlay:** the layer-shell overlay was visible during the take and did not
  take keyboard focus; the active window stayed the target application
  throughout the insertions.
- **Focus-change refusal:** when the target changed mid-take, the uncommitted
  remainder was copied to the clipboard instead of being inserted (the T06
  clipboard-only fallback; no blind paste).
- **Tray:** Start and Stop from the tray menu controlled the take alongside
  the CLI/Right Alt path.
- **Clean quit:** the explicit quit removed the door endpoint files, dropped
  the tray and exited the process; no stale endpoint files or leftover
  process/window/tray item remained.
- **Logs:** no transcript text or API key appeared in the rolling log.

T21 hardening from the same review cycle (covered by the headless probes in
`tests/surfaces_probe.rs`):

- Deferred window-creation callbacks re-check the desired state before opening
  and before assigning the handle: the overlay opens only while the core
  snapshot is still active and the host is not quitting, and the main window
  only while the host is not quitting (and no main window already exists).
  Stale requests are discarded; a window created by a request that went stale
  is removed instead of being left behind.
- If clearing the overlay's input region (`set_input_region(Some(&[]))`)
  fails, the newly created layer window is removed and the overlay is
  recorded unavailable; a mapped layer with the default full input region is
  never left behind.

## T22–T24 production surfaces (2026-12-15)

The headless probes in `tests/surfaces_probe.rs` cover the T22–T24 contract:
the suite titlebar and rail (History default, About, Settings), the MIT About
row with version/commit/channel and installed siblings, window-box
save/restore/clamping with unknown settings preserved, the full tray menu and
phase icons/tooltips, autostart create/remove, close-to-tray true/false, the
complete overlay state machine and its real 13-band level updates, and the
settings key/doctor/history APIs used by T25/T30–T32.

An agent-run real-desktop pass ran the production binary on Hyprland
workspace 97 with a scratch HOME/XDG (no key import, no owner config or
service changes; the owner's active window and workspace stayed untouched):

- The SNI tray registered with a 32x32 `IconPixmap` rasterized from the T08
  `scribe-tray-*.svg` assets, the bounded plain-text tooltip
  `Idle — No transcript yet`, and the full menu (Open, Start, Stop, History,
  Settings, Retry failed take [disabled], Resume media [disabled], Phase:
  Idle, Quit). The tray thread and SNI watcher retry when the host is absent;
  this pass observed the registered state.
- Tray `Activate` (left-click) opened a real window with `class=warp-scribe`
  and `title=Warp Scribe` on the agent workspace while the owner's window
  remained active; the window rendered the real suite shell and About list.
  Captures: `/tmp/warp-scribe-phase2-captures/history-window-final.jpg` and
  `/tmp/warp-scribe-phase2-captures/about-license-window-final.jpg` (scratch
  HOME, empty history; no transcript or key).
- The autostart entry was written under the scratch XDG config with a quoted
  executable path, `--background` and `StartupWMClass=warp-scribe`.
- Tray `Quit` exited cleanly: no process, window, SNI item, `ipc.port` or
  `ipc.token` remained; the instance lock file was released and autostart
  remained; the logs contained no key or transcript.
- The About detail showed Warp Scribe's MIT row and the detected installed
  siblings (Warp Station 0.1.135, Warp Agent 0.1.106, Warp Notes 0.1.46,
  Warp Flow 0.1.109, Warp Pomodoro 0.2.41) plus Copy version and the full
  MIT licence dialog.
- `warp-scribe-cli` remained free of GPUI symbols after the app-local asset
  source replaced the kit-backed one (`nm -C` and `strings` count 0); the
  debug CLI grew to 65 MB from the T26–T28 core features (the earlier 38 MB
  baseline), not from GPUI.

The live take/overlay still and animation checks with real audio and the
owner's pointer pass-through/raise-existing-window/display checks remain
owner-assisted; no headless claim is made for those.

## Remaining owner-assisted steps

These are the remaining parts of the T07/T21 cards that an agent must not
perform on the owner's focused app:

1. Click once in the target application underneath the overlay's rectangle to
   confirm pointer input passes through (empty input region).
2. If an existing main window is open, left-click the tray to confirm the
   existing window is raised/focused (the agent-run check opened the main
   window from a closed state; raising an existing Wayland window relies on
   GPUI's `Window::activate_window` xdg-activation request because GPUI 0.3.11
   exposes no API to pass ksni's `current_xdg_activation_token()` to it).
3. On a multi-monitor machine, check which output receives the overlay with
   `display_id: None` and whether the T24 display setting is needed (open
   question 3).
4. Only if X11 must be supported: evaluate the `WindowKind::PopUp`
   override-redirect fallback on a live X11 session; the gate session is
   Wayland-only.
5. T22: titlebar drag/resize and remembered window-box movement across real
   displays; review the Settings page on a real window.
6. T23: tray Start/Stop with a live take; actual login autostart and a
   duplicate login launch; live SNI host restart; `close_to_tray=false` real
   close.
7. T24: live overlay still/animation/focus retention and timings with real
   audio, plus `show_popup`, reduce-motion, error and no-speech states on the
   real desktop.
8. T25: real external-app History re-paste matrix (GTK Wayland, XWayland,
   terminal, Chromium), including the changed-target negative, own-window,
   no-focus-token and missing-tracker cases; the fallback must copy once and
   never synthesize a paste or leak transcript text. Also inspect the History
   pane visually.
9. T29: `doctor --json`, `doctor --online` and `verify-key` with the real key
   (free realtime handshake, no audio), plus production doctor diagnostics
   with the real running app/fcitx5/compositor; no key may be printed.
10. T30–T32: real-window Settings pane review, live key verification/store,
    doctor/import refresh, held-player Resume, and a fresh-HOME onboarding
    pass (disclosure, key, import report, addon install without auto-restart,
    snippet generation/load, autostart, finish/skip). The snippet must be
    loaded by the owner at the end of `hyprland.lua`; the app never edits that
    file.

The literal typing/live-dictation pass that was open after T07 is covered by
the T21 owner-assisted spot-check above (Zenity GTK3 entry and Alacritty
Wayland terminal); pointer pass-through, raising an already-open window and
multi-monitor placement remain open.

### UI review follow-up — overlay window plate (2026-12-16)

The owner's live dictation recording (2026-12-16) showed the overlay card
inside a visible rectangular plate with a thin border at the layer-shell
window bounds. The card itself rendered correctly, the overlay stayed
non-focusing and Right Alt dictation worked; the plate was the issue.

Root cause: the production overlay opened through `gpui_kit::open_window`,
which wraps the view in `gpui_base::Root`. The component `WindowState`
plugin's style paints `theme.background` on the root and its decorate step
adds the kit window border. On a normal window that is the intended chrome; on
a transparent layer-shell surface it becomes an opaque rectangle around the
rounded card. The window options already requested a transparent background;
the wrapper, not the layer-shell options, painted the plate.

`src/host.rs::open_overlay_window` now opens the `OverlayView` with raw
`cx.open_window` (no `gpui_base::Root`), preserving the layer-shell options,
input-region clear and non-focusing contract. `tests/surfaces_probe.rs` adds
`the_overlay_is_a_raw_layer_view_without_the_kit_root`, which asserts the kit
Root is absent and the overlay view itself is the window root. The same
2026-12-16 review also led to clearer onboarding copy: the ready banner names
the remaining manual Hyprland load step and the Right Alt card places the load
line before the file/CLI paths. The owner still needs to re-check the real
desktop rendering of the corrected overlay before T39/Checkpoint F.

### Owner titlebar follow-up — Hyprland controls and close routing (2026-12-16)

The owner's 0.1.38 acceptance pass reported two titlebar defects: a
maximize/zoom control appeared in Hyprland, and closing with the X did not
reliably follow the close-to-tray setting. Both are addressed in the next
candidate:

- **No zoom control on Hyprland/Wayland.** The kit's `zoom_control_in_render`
  shows the zoom control for tiled windows and asks Hyprland via `hyprctl`
  whether the surface floats. Warp Scribe hides the control on Hyprland and on
  any Wayland session, without calling the probe from the render path (the app
  keeps Hyprland IPC out of production). The kit already hides minimize on
  Hyprland, so only Close remains there.
- **Close requests always go through close-to-tray.** Root cause: the titlebar
  X called `Host::close_main` synchronously inside the click listener. GPUI
  removes the window from its map while dispatching that window's input, so
  the nested `window.update(remove_window)` returned `Err`. With close-to-tray
  on, the remove/log branch was skipped and the window stayed open; with it off
  the following explicit-quit branch still exited, which is why that half
  appeared to work. The titlebar X now queues `HostEvent::CloseMain` through
  `Host::request_close`. The main window also registers
  `window.on_window_should_close` and queues the same event, returning false so
  the platform cannot destroy the surface around the setting. The host pump
  runs `Host::close_main` outside the window update. `tests/surfaces_probe.rs`
  adds `a_platform_close_request_uses_the_close_to_tray_path` and pumps the
  timer after the titlebar X click.

The owner still needs to re-test the X button and confirm no maximize control
appears in Hyprland before T39/Checkpoint F.

### Owner overlay follow-up — larger live text (2026-12-16)

The owner's live dictation review reported that the live text in the listening
overlay card was visually much smaller than the card. The chosen direction was
to keep the overlay/card footprint and make the live text larger, wrapping up to
two lines.

- `OverlayView::render` uses `theme::font_list_title()` (20 px at the default
  scale) with a 1.2 relative line height and a two-line clamp for the listening
  detail. The 13 bands moved from below the detail into the heading row so two
  lines still fit the unchanged 480×92 card inside the 520×124 window.
- Finished/error detail keeps the meta type step and also clamps at two lines.
  The live partial stays bounded to the old 40-character tail plus ellipsis and
  never commits.
- Tests: `the_live_detail_uses_the_larger_title_size_and_bands_sit_in_the_header`
  and `a_long_overlay_detail_clamps_to_two_lines_inside_the_card`; the existing
  listening probe asserts the card size. The T07-era 480×96 figure in the exact
  options list above is superseded by the current 520×124 / 480×92 footprint.

The owner re-tested the live overlay on 0.1.40 and passed the larger live text,
two-line wrap and heading-row band checks.

### Owner direction — no old-app import, five-second overlay watchdog (2026-12-16)

The owner's next T39 review removed two open dispositions and added one:

- **Remove the old-app import completely.** There is no migration feature: no
  reading of the old `omarchy-scribe` settings, key, history or language file,
  no `import-omarchy-scribe.json`, no onboarding/Settings import report, no
  `doctor` import check, no `config path` import field, and no import tests,
  fixtures or TOML direct dependencies. `Paths` resolves only the new tree;
  `control::prepare(env)` has no import confirmation parameter; onboarding
  still completes without the removed card.
- **Add the five-second overlay watchdog.** `host::OVERLAY_WATCHDOG` is five
  seconds. The host tracks core activity while the overlay is active (phase or
  status change, `Partial`, `Level`, `Outcome` and the session heartbeat);
  when the deadline passes it hides the overdue window without faking a phase
  change, clears stale partial/bands, and restores the card on the next fresh
  report. `AppEffects` forwards the recording session's two-second heartbeat as
  `CoreUpdate::Heartbeat`, so quietly recording takes stay visible.
- Tests: `the_overlay_watchdog_hides_an_overdue_active_card_until_the_core_reports_again`,
  `quiet_recording_heartbeats_keep_the_active_overlay_alive`, the AppEffects
  heartbeat assertion, and the updated onboarding/settings probes that assert
  no import surface is rendered while old files remain untouched.

The owner's T39/T40 direction treats the remaining documented differences as
accepted; the parity audit and release records carry the final disposition.

## Consequences

- T21/T22 must keep the host entity strongly referenced for the app lifetime
  (background launches have no window) and must open/render windows outside a
  host (or store) update, because `gpui_kit::open_window` renders
  synchronously. Deferring the open is the pattern proven here.
- T23/T24 own the production tray (real phase icons, Start/Stop, History,
  Settings, status, Retry, Resume media, Quit) and the real overlay states
  (13-band level display, reduce motion, no fake success); the probe's icon
  rasterizer and `--probe-overlay-ms` hook are throwaway.
- On Wayland, use `KeyboardInteractivity::None`, never call `cx.activate` for
  the overlay, clear the input region, and treat Open overlay failure as
  "no overlay", never as a focusable fallback. On X11, do not request
  `LayerShell`. Open the overlay with raw `cx.open_window`; the kit
  `gpui_kit::open_window` Root paints window chrome that a layer surface must
  not show.
- Raising an already-open main window from the tray should be re-checked with
  the owner; if the compositor declines the activation token, the window still
  exists and the tray row remains a no-op rather than stealing focus.
- This ADR records no headless claim for focus, placement or tray; those rest
  on the real-desktop evidence above and the owner steps still open.
