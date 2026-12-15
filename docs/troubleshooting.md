# Troubleshooting

Start with the read-only diagnostics:

```sh
warp-scribe-cli doctor
warp-scribe-cli status
warp-scribe-cli addon status
```

`doctor` never starts the app, edits a file, restarts a service or opens the
microphone. Each line is `ok`, `warn` or `fail` with a hint; warnings do not
fail the command, any `fail` exits 1. `--json` gives a pretty array of
`{id, level, message, hint}` for a report. `--online` adds the realtime key
handshake (network, no audio uploaded). The standalone `config`, `history`,
`usage`, `copy-last`, `media` and `transcribe` commands and the app-required
`settings`, `retry-last`, `history clear` and `paste-last` commands are
implemented (T33/T34). The History view/re-paste (T25), Settings panes
(T30–T31) and onboarding (T32) are landed; all v0.1 implementation tasks
through T34 are complete. See [CLI reference](cli.md) and
[Status and coverage](parity.md).

> **Documentation status:** interim documentation for v0.1 Linux (app baseline
> 0.1.34, commit `4656c64`). All v0.1 implementation tasks through T34 are
> landed; remaining work is the T39 parity audit/owner acceptance and T40
> release/pin.

## Common failures

| Symptom | What it means | Fix |
|---|---|---|
| `no ElevenLabs API key found` (`key_present` fail) | Neither `ELEVENLABS_API_KEY` nor `~/.warp/scribe/api-key` has a key. | Export `ELEVENLABS_API_KEY` for the app's environment, or save the key at `~/.warp/scribe/api-key` with mode `0600`. `verify-key`/`doctor --online` check it without uploading audio. |
| `key file permission problem` (`key_permissions` warn) | The key still loads, but group/other users can read it. | `chmod 600 ~/.warp/scribe/api-key` and `chmod 700 ~/.warp/scribe`. |
| `API key rejected` / `verify-key` refusal | The key, account, model, terms or quota is not accepted; the line names the reason. | Check the key and account in the ElevenLabs dashboard; try `doctor --online` again, or `config check` for source/permission warnings. A rejected key is never printed. |
| `the Warp Scribe app is not running` (`app` fail) | The doctor ran while no app/core door was running; doctor never launches it. | Start Warp Scribe from the launcher, autostart or `warp-scribe --background`; then re-run doctor. |
| `Warp Scribe is not running` from the CLI | `start`/`stop`/`toggle`/`status`/`quit` need the running app and never auto-launch it. | Start the app (or enable start at login); a hold key alone cannot start it. |
| Right Alt does nothing | The snippet is not generated, not loaded, loaded before another binding, or the app is not running. | Run `doctor` and check `keybinding`. Generate the snippet in onboarding or Settings → General → Open setup (its Right Alt keybinding card writes `~/.warp/scribe/hyprland/warp-scribe.lua` with the installed CLI path; the seed is `examples/hyprland/warp-scribe.lua`), add the single load line at the **end** of `~/.config/hypr/hyprland.lua`, and reload Hyprland yourself. Warp Scribe never edits or reloads Hyprland. |
| A config reload mid-hold leaves a take recording | The snippet's hold marker was not consumed because the snippet was not loaded or its stop command failed. | Reload Hyprland with the snippet loaded after the stock bindings; the snippet's reload handling sends the missing stop on load. Check that `warp-scribe-cli` is at the path baked into the snippet or set `WARP_SCRIBE_CLI`. |
| `fcitx5 is not running` (`fcitx5_service`) | fcitx5 is not up in this session, so the addon cannot be probed; clipboard-only fallback still works in `auto`/`deferred`. | Start fcitx5 and check `DBUS_SESSION_BUS_ADDRESS`; re-run doctor. The app never restarts fcitx5. |
| `addon not installed` (`addon_loaded`) | The Warp Scribe payload/conf are missing. | Run `warp-scribe-cli addon install` (user-owned files only), then restart fcitx5 yourself. If the route is unavailable, follow the printed manual steps. |
| `restart needed` / addon installed but not loaded | The user drop-in is configured, but the running fcitx5 still has the old environment. | Restart fcitx5 yourself (`systemctl --user restart <the discovered unit>`, or log out/in), then re-run `addon status`/`doctor`. |
| `systemd user loader route is unavailable` | fcitx5 is not running inside a discoverable systemd user `.service` unit, or the unit/PID could not be confirmed. | Run `warp-scribe-cli addon status`; it prints the manual `FCITX_ADDON_DIRS` environment step and the explicit administrator fallback. The app does not guess a unit or write `/usr`. |
| `no focused text input` (`addon_probe` warn) | fcitx5 is up and the addon is loaded, but no input context currently has focus (empty/stale token). | Click into a text field and re-run doctor. With `auto`, a take still records and copies at stop if no live context is available. |
| Text is copied instead of inserted, with `last_outcome: copied` | The T06 owner-approved v0.1 fallback is **clipboard-only**: no context, focus change, addon/fcitx failure or a Warp Scribe window focused leads to copying the text; no synthetic paste is sent. A plain `Dictation notice` desktop notification reports the lost-live/focus/copy state (when `notify-send` is available). | Paste the text manually (Ctrl+V / Ctrl+Shift+V in a terminal). Check `addon status`, `doctor` and that the target field has an fcitx5 context before starting. This is expected in v0.1, not a silent failure. |
| `clipboard = "restore"` did not restore the old clipboard | Under the clipboard-only route there is no paste/restore step, so `restore` and `paste_settle_ms` are inert. | Use `keep` (the transcript stays on the clipboard) and paste manually; restore behaviour is reserved for a future approved paste route. |
| `live` never types, only copies | `inject = "live"` refuses to paste; missing addon/context or a focus change copies the transcript (or remainder). | Fix fcitx5/addon/focus, or switch to `inject = "auto"` for live-when-possible plus copy fallback. |
| `live_disabled` | `inject = "live"` was used with the push-to-talk pair while `hold_live = false`. | Set `hold_live = true`, use `toggle`, or switch to `auto`; the transcript is copied instead of lost. |
| `addon_missing` | fcitx5 is reachable but the Warp Scribe addon is not loaded. | `warp-scribe-cli addon install`; restart fcitx5 yourself; `warp-scribe-cli doctor`. Warp Scribe does not modify the old `/scribe` addon. |
| `fcitx_down` | No usable fcitx5 D-Bus service/session bus. | Start fcitx5 in the graphical session; check `echo "$DBUS_SESSION_BUS_ADDRESS"`. |
| `focus_lost` / `commit_failed` | The focused input context changed, or fcitx5 did not answer within `commit_timeout_ms`. | The uncommitted text is copied once and a plain `Dictation notice` reports it; paste it manually. Check fcitx5 logs; adjust `commit_timeout_ms` only if needed. |
| `clipboard_failed` | `wl-copy` is missing or could not write the clipboard. | Install `wl-clipboard`; the failed take keeps its WAV for retry so the text is not lost. |
| `pw-record is not on PATH` (`bin_pw_record` fail) | PipeWire capture is unavailable. | Install PipeWire tools so `pw-record` is on the app's PATH; check `wpctl status`. |
| `pw-play` warning / no tones | Tone playback needs `pw-play`; missing/failed playback never fails dictation. | Install PipeWire tools or set `tones = false`. |
| `wl-paste` warning | Only the restore helper uses `wl-paste`; restore is inert in v0.1. | Install `wl-clipboard` if you want the helper available; it does not affect the current clipboard-only route. |
| `wayland_protocols` warning | The compositor does not advertise the wlroots foreign-toplevel/virtual-keyboard protocols. | Live typing through fcitx5 does not need them; the fallback stays clipboard-only. Run inside a Wayland session for an accurate check. |
| Overlay does not appear, or `Overlay: disabled` | `show_popup = false`, the session is not Wayland/layer-shell capable, or layer-shell creation failed; the app never substitutes a focus-stealing window. | Set `show_popup = true`; check the Wayland session and compositor layer-shell support. Tray and main window still show the state. |
| Tray icon missing (`tray unavailable`) | No StatusNotifierItem host/D-Bus or the tray thread could not register; the app keeps running without a tray. | Start the desktop's SNI host; use `--background`/main window or CLI; check the log for the reason. |
| App starts at login and leaves a window open | The autostart entry was created without `--background` or is stale. | Check `doctor`'s `autostart` check and `$XDG_CONFIG_HOME/autostart/warp-scribe.desktop`; toggle `start_at_login` off/on in settings to rewrite it (doctor never writes it). |
| Closing the main window quits the app | `close_to_tray = false` is set. | Set `close_to_tray = true` to leave the tray/core running; with it false closing is the explicit quit path. |
| Second launch opens nothing / exits | A live instance already owns the door; a normal second launch forwards `open` (or a background launch pings) and exits without creating a second core. | Use the existing window/tray; check `status` and that no stale endpoint is being used. |
| Media is still paused after a dictation | The app stopped/crashed before release, or the player could not be paused and was muted. | The ticket is recovered on next app start; use the tray/UI Resume media action or `warp-scribe-cli media resume` (works with the app stopped). A player whose volume you changed is not overridden; set its volume manually. |
| A failed take is stuck / retry says already done | Failed WAVs stay for recovery; a retry writes an **empty** `0600` `<take>.txt` metadata marker before delivering and ignores takes with a marker on later calls. The marker holds no transcript text. | Check `doctor`'s `recovery`/`spool` checks and `~/.warp/scribe/recordings/`; the tray Retry action, notification Retry action, or `warp-scribe-cli retry-last` transcribes the newest failed WAV. A `.txt` marker means that take was already delivered once; remove it only if you intend to retry the same audio again. |
| Text was copied from `retry-last` instead of inserted | Under the T06 clipboard-only route the retry path's paste seam refuses; the recovered text is copied once, recorded in history when history is enabled, and the WAV is deleted. | Paste the text manually; it is also in history when history is enabled. The CLI success line names the clipboard/history and the empty finished marker. |
| `settings set` refused during a take | Only `keyterms` may change while a dictation is connecting/recording/finalising. | Stop the take (`warp-scribe-cli stop`) and retry the edit; changed keyterms are sent live, other keys are refused and leave the running/file config unchanged. |
| `settings`/`history clear`/`paste-last` says `Warp Scribe is not running` | Those commands require the app's door and never launch it. | Start the app (`warp-scribe` or `warp-scribe --background`); use `config`/`history`/`usage`/`copy-last`/`media` for standalone reads. |
| `history clear` did not clear anything | Without `--yes` it only reports the exact count (`This removes N history entries.` / confirm line) and exits 0. | Re-run `warp-scribe-cli history clear --yes` against the running app; a typo/extra argument is exit 2 and never clears. |
| `paste-last` or History Paste copied instead of inserting | Under T06 Option A, if no external target/focus token can be confirmed (Warp Scribe focused, focus changed, no focused text input, addon/fcitx failed), the core copies once to the clipboard with a safe reason; it never sends a synthetic paste. The History UI reopens with the copy message after hiding for the handoff. | Paste manually; check the target focus, `addon status` and `doctor`. A busy take refuses with `stop the current dictation before pasting a history entry` and the UI disables Paste; stop the take and retry. |
| `paste-last` says no entry / empty entry | The selected or newest history entry was missing or had only whitespace; nothing was pasted. | Check `warp-scribe-cli history --json`; use `--id <entry>`. Errors never print the transcript. |
| History view's Paste leaves the window hidden | A committed insert deliberately leaves the external target focused; the window stays hidden so text lands there. A clipboard-copy fallback or error reopens History with the safe notice/error. | Reopen Warp Scribe from the tray/launcher when you want History back. Check the History notice/error, `addon status` and `doctor` if it copied instead of inserting. |
| History search shows `No history entries match this search.` | The Turkish-lenient search query matched no entry; an empty query shows all entries. | Clear or edit the search field, or check `history = false`/retention settings if history is unexpectedly empty. |
| History Copy/Delete/clear do not behave as expected | Copy writes the selected transcript to the clipboard and shows a notice; Delete removes one entry (a missing entry reports `That history entry is no longer in history.`); Clear is two-step with the exact count and runs through the core's serialized history path; usage reflects stored entries. | Retry the action; if a clear/delete error appears, check permissions on `~/.warp/scribe/history.json` (`0600` in a `0700` directory) and run `doctor`. A corrupt history is backed up to `history.json.bak` and starts fresh. |
| A notification is missing or has no Retry button | The notification server may lack action support or `notify-send` may be missing; failure and lost-live/copy notices are best-effort and never fail dictation. | Install libnotify (`notify-send`); the tray/overlay/status still show the error/copied state. Failure notifications fall back to a plain bounded message when actions are unsupported. |
| `history.json` warning / history lost | A corrupt or unknown-version history is copied to `history.json.bak` and a fresh empty history starts. | Inspect the backup; fix permissions (`chmod 600`). Doctor never modifies history. `history = false` stops writes but keeps the file. |
| Import report says `malformed_config` or `failed` | The old config could not be read/parsed. Nothing was imported; a failed/malformed report is retried on the next start once fixed. | Fix the old `~/.config/omarchy-scribe/config.toml` or inspect `import-omarchy-scribe.json` for the line/column/message; the old tree is never written by Warp Scribe. |
| Import report says `needs_confirmation` | New Warp Scribe settings already exist; the importer will not overwrite them. The report is shown in onboarding and Settings → Diagnostics, but this build has no UI/CLI action that performs the confirmed overwrite (the core exposes `control::prepare(env, true)` / `ImportOptions::confirmed`). | Copy wanted settings by hand (or use the confirmed core path); existing new settings stay in place. This missing confirmation route is recorded as a gap in [Status and coverage](parity.md). |
| First-run setup says `Not ready yet` or keeps showing Continue setup | Setup is not ready until a key is present, the addon is loaded or restart-needed, and the Right Alt snippet is generated. Skipping/finishing-not-ready never writes `onboarding.json`, so History shows Continue setup and Settings → General has Open setup. | Complete the missing cards (or use `verify-key`/`addon install` from the CLI); restart fcitx5 yourself if addon status says restart needed. Finishing once writes the marker and stops the launch flow. |
| Settings key Verify & save says the key was rejected | The free realtime handshake refused the candidate key; nothing was stored/echoed and the existing key/file is untouched. | Check the key/account/model in the ElevenLabs dashboard; Verify current key checks the environment/file key without uploading audio. An `ELEVENLABS_API_KEY` environment key takes precedence and is not copied into the key file. |
| Settings Injection says Restore / Paste settle is inert | Under T06 Option A (clipboard-only) `clipboard = restore` and `paste_settle_ms` are guarded-paste-only and inert; the Settings panes label them explicitly. | Use `clipboard = keep` and paste manually; no synthetic paste or restore is attempted in v0.1. |
| `config` doctor fail | `settings.json` is malformed, has a newer `schema_version`, or contains invalid values. | Fix the named file by hand; the app runs with defaults and leaves a malformed/newer file untouched. `doctor` never rewrites settings. |
| App exits immediately at login | The graphical session/Wayland/HOME environment is incomplete, or paths cannot resolve. | Check `~/.warp/logs` for the error; run `warp-scribe --version` and `warp-scribe-cli doctor` in that environment; ensure `HOME` is set. |
| `Warp Scribe` command not found | The binaries are not installed or `~/.local/bin` is not on the graphical session's PATH. | Install the suite bundle or add the extracted bundle's `bin/` to `PATH`; log out/in after changing session PATH. |

## Logs and evidence

- Application log: daily-rolling files under `~/.warp/logs` (prefix
  `warpscribe-`). They contain state/error sentences, not the key or
  transcript text. `RUST_LOG=debug` can raise the level if needed.
- fcitx5 log: use the user unit's journal/log for the **discovered** unit
  (`systemctl --user status <unit>`); Warp Scribe neither names a specific
  desktop unit in code nor restarts it.
- Read-only evidence to include in a report: `warp-scribe-cli --version`,
  `warp-scribe-cli doctor --json`, `warp-scribe-cli status --json` (remove the
  `last_transcript` field before posting), `warp-scribe-cli addon status
  --json`, and the generated snippet path check. Never include a transcript,
  an API key, an audio file or your private `settings.json` in a public issue.
- The old `omarchy-scribe` service, addon and files are not part of Warp
  Scribe's lifecycle; do not remove or reconfigure them while diagnosing Warp
  Scribe.

## Reset and repair

To make Warp Scribe start with default settings without touching the old app,
move the settings file aside and restart the app:

```sh
mv ~/.warp/scribe/settings.json ~/.warp/scribe/settings.json.bak
# then restart Warp Scribe (or start it again)
```

The app does not rewrite a malformed or newer-schema settings file on startup;
moving it aside makes the defaults active. History is separate: a corrupt file
is copied to `history.json.bak` automatically, and deleting `history.json`
starts a fresh history on the next write. Failed recordings remain in
`~/.warp/scribe/recordings/` until retried/pruned or removed by you; the
newest failed take is always kept by the pruner. Generated cues in `cues/` can
be deleted and are recreated on demand.

To reinstall only the addon files, run `warp-scribe-cli addon uninstall` then
`warp-scribe-cli addon install`, and restart fcitx5 yourself. To check the
Key/right-alt setup after a repair, re-run `warp-scribe-cli doctor` and verify
the generated snippet still has the load line at the end of your Hyprland
config. The app never edits your compositor configuration.
