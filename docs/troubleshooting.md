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
(T30–T31) and onboarding (T32) are part of the v0.1.42 release. See
[CLI reference](cli.md) and
[Status and coverage](parity.md).
With `engine = "whisper"`, `doctor` adds `local_model` and `local_runtime` and
treats a missing API key as an OK info note; it never downloads the model.

> **Documentation status:** current documentation for the v0.1.42 Linux
> release (T39 parity audit and T40 release/suite pin recorded), plus the
> local Whisper Medium dictation engine implemented in the current checkout
> (not part of the published v0.1.42 assets). See
> [Status and coverage](parity.md).

## Common failures

| Symptom | What it means | Fix |
|---|---|---|
| `no ElevenLabs API key found` (`key_present` fail) | Neither `ELEVENLABS_API_KEY` nor `~/.warp/scribe/api-key` has a key. | Export `ELEVENLABS_API_KEY` for the app's environment, or save the key at `~/.warp/scribe/api-key` with mode `0600`. `verify-key`/`doctor --online` check it without uploading audio. |
| `key_present` says no key but `ok` (local engine) | `engine = "whisper"` is selected; the local engine does not need an API key. `verify-key` and `doctor --online` remain cloud checks, so `verify-key` still reports no key. | No action for local dictation. Add a key only if you switch `engine` back to `elevenlabs`. |
| `key file permission problem` (`key_permissions` warn) | The key still loads, but group/other users can read it. | `chmod 600 ~/.warp/scribe/api-key` and `chmod 700 ~/.warp/scribe`. |
| `API key rejected` / `verify-key` refusal | The key, account, model, terms or quota is not accepted; the line names the reason. | Check the key and account in the ElevenLabs dashboard; try `doctor --online` again, or `config check` for source/permission warnings. A rejected key is never printed. |
| `the <selected model> model is not ready` or `local_model` fail (`not found`) | `engine = "whisper"` is selected but the selected pinned file under `~/.warp/scribe/models/` is absent (or only a `.part` file remains). Local dictation refuses to start. | Open Settings → Dictation (or onboarding → Local) and press **Download**; or place the pinned file manually in `~/.warp/scribe/models/`. `doctor` reports the selected model state but never downloads. No API key is needed. |
| `local_model` fail (`not the pinned model` / checksum or size mismatch) | A file named `ggml-medium-q8_0.bin` exists but is truncated, the wrong quantization/model, or otherwise not the pinned file. | Download it again from Settings → Dictation, or replace it manually with the pinned 823,369,779-byte file (`SHA-256 42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502`). There is no model picker or small/base/turbo fallback. |
| `local_model` warn (`download is in progress`) | A `.part` download exists and has not finished/verified. | Wait for the Settings/onboarding download to complete; progress is read from the `.part` file. If it failed, the partial is removed and the card offers retry. |
| Whisper model download failed (HTTP error, wrong length or checksum) | The request to Hugging Face failed, the server returned a non-2xx/wrong-length response, or the bytes failed the SHA-256 check. | Check network access to `huggingface.co`, free disk space under `~/.warp/scribe/models/`, and retry from the model card. Any failure removes the partial; an existing verified model is left alone. Only the explicit download uses the network; `doctor` never downloads. |
| First local take is slow / final text arrives late | The ~0.8 GB model is loaded and warm-up inference runs on the CPU; previews refresh every 5 s of audio over the last 8 s, and finals wait for 0.6 s of silence (or the 25 s segment limit). Audio captured while the local model loads at the start of a take is replayed to Whisper (up to two minutes), so those opening words are not lost. At stop, capture ends immediately and the tail final still has to run: the overlay shows `Transcribing…` while the take finalises, a second shortcut press is refused instead of starting another recording, and paused media returns 2 s after recording ends (not after transcription). The local engine keeps a long stop-drain bound while the cloud path keeps its short realtime drain. This is not a streaming engine. | Give the first take a few extra seconds; later segments reuse the loaded engine. Check CPU load and available RAM (about 1.6 GB class is expected for the default model while loaded). Tune the local engine under Settings → Dictation: the recommended starting point on a hybrid 15 W laptop is 6–8 inference threads instead of auto's all logical CPUs, beam 1–2 for speed, "Adapt encoder to audio length" on for short batch takes, and a smaller model such as Medium q5_0 or Small q8_0 if accuracy allows. Use batch mode for the lowest total CPU work. For the GPU option, build with `cargo build --features vulkan` (Vulkan headers and glslc) and compare CPU vs GPU on the machine; the integrated GPU shares memory bandwidth and power with the CPU and may not be faster. |
| Local engine seems to need a key, or Settings hides Scribe fields | `engine = "whisper"` hides the Scribe-only fields in Settings → Dictation and skips the onboarding API-key card; the local route needs no key and sends no dictation audio to the network. Settings → General can still show the API-key/verify section, which local dictation does not use. | That is expected. Use `whisper_language` (separate from the ElevenLabs `language`) and `keyterms` for local dictation; the Scribe-only settings have no local effect. |
| `fallback_to_local` is on but retry still uses the cloud | The fallback only applies while `engine = "elevenlabs"`, only to a failed take's retry (UI Retry / `retry-last`), and only when the pinned model is present and SHA-256 verified. Mid-take reconnect and take-start cloud errors never switch engines. | Set `engine` to `elevenlabs` and `fallback_to_local` to `true`, download/verify the model (`doctor` → `local_model`), then retry the failed take. Check `status`/`history` for the selected local model id (`whisper-medium` by default) to see whether the local model ran. |
| Local retry failed and the WAV is still in `recordings/` | The local model failed to load or transcribe. The WAV stays spooled for a manual retry; there is no automatic cloud retry after a local retry failure. | Fix the model (`doctor`, download again) and retry, or set `engine` to `elevenlabs` / turn `fallback_to_local` off and retry from the tray or with `retry-last` if you want the cloud attempt. |
| Switch back from local Whisper to cloud | `engine` is still `whisper`; cloud takes need an ElevenLabs key. | Run `warp-scribe-cli settings set engine elevenlabs` (idle; applies to the next take) and make sure a key is configured. If the app started without a key and you saved one in this session, restart Warp Scribe. The downloaded model stays in `~/.warp/scribe/models/`; delete that directory to reclaim ~0.8 GB. |
| App/download looks bigger, and there is no model in the bundle | whisper.cpp is compiled into both binaries (so the app grows); the ~0.8 GB model is never bundled. | Expected. Download the model on request or place it manually under `~/.warp/scribe/models/`. Only medium q8_0 is supported. |
| `the Warp Scribe app is not running` (`app` fail) | The doctor ran while no app/core door was running; doctor never launches it. | Start Warp Scribe from the launcher, autostart or `warp-scribe --background`; then re-run doctor. |
| `Warp Scribe is not running` from the CLI | `start`/`stop`/`toggle`/`status`/`quit` need the running app and never auto-launch it. | Start the app (or enable start at login); a hold key alone cannot start it. |
| Dictation shortcut does nothing | Wrong shortcut, no keyboard trigger on Linux, snippet not generated/loaded or loaded before another binding, a combination already grabbed by the desktop, or the app is not running. On Windows, RegisterHotKey has no hold-to-talk: one press starts and the next stops, and Right Alt alone or a Windows-key combination cannot be registered. | On Windows open Settings → General → Dictation shortcut: the default is Ctrl+Shift+Space, and a refused registration (reserved combination) is shown beside it. Run `doctor` and check `keybinding` on Linux. On Linux confirm the shortcut (default Right Alt; use Reset to Right Alt if unsure), regenerate the snippet in onboarding or Settings → General → Open setup (its card writes `~/.warp/scribe/hyprland/warp-scribe.lua` for the selected shortcut; the seed is `examples/hyprland/warp-scribe.lua`), add the single load line at the **end** of `~/.config/hypr/hyprland.lua`, and reload Hyprland yourself. Warp Scribe never edits or reloads Hyprland. |
| A config reload mid-hold leaves a take recording | The snippet's hold marker was not consumed because the snippet was not loaded or its stop command failed. | Reload Hyprland with the snippet loaded after the stock bindings; the snippet's reload handling sends the missing stop on load. Check that `warp-scribe-cli` is at the path baked into the snippet or set `WARP_SCRIBE_CLI`. |
| `fcitx5 is not running` (`fcitx5_service`) | fcitx5 is not up in this session, so the addon cannot be probed; clipboard-only fallback still works in `auto`/`deferred`. | Start fcitx5 and check `DBUS_SESSION_BUS_ADDRESS`; re-run doctor. The app never restarts fcitx5. |
| `addon not installed` (`addon_loaded`) | The Warp Scribe payload/conf are missing. | Run `warp-scribe-cli addon install` (user-owned files only), then restart fcitx5 yourself. If the route is unavailable, follow the printed manual steps. |
| `restart needed` / addon installed but not loaded | The user drop-in is configured, but the running fcitx5 still has the old environment. | Restart fcitx5 yourself (`systemctl --user restart <the discovered unit>`, or log out/in), then re-run `addon status`/`doctor`. |
| `systemd user loader route is unavailable` | fcitx5 is not running inside a discoverable systemd user `.service` unit, or the unit/PID could not be confirmed. | Run `warp-scribe-cli addon status`; it prints the manual `FCITX_ADDON_DIRS` environment step and the explicit administrator fallback. The app does not guess a unit or write `/usr`. |
| `no focused text input` (`addon_probe` warn) | fcitx5 is up and the addon is loaded, but no input context currently has focus (empty/stale token). | Click into a text field and re-run doctor. With `auto`, a take still records and copies at stop if no live context is available. |
| Text is copied instead of inserted, with `last_outcome: copied` | The T06 owner-approved v0.1 fallback is **clipboard-only**: no context, focus change, addon/fcitx failure or a Warp Scribe window focused leads to copying the text; no synthetic paste is sent. A plain `Dictation notice` desktop notification reports the lost-live/focus/copy state (when `notify-send` is available). | Paste the text manually (Ctrl+V / Ctrl+Shift+V in a terminal). Check `addon status`, `doctor` and that the target field has an fcitx5 context before starting. This is expected in v0.1, not a silent failure. |
| Want no synthetic typing at all (e.g. Windows AV/EDR policy) | Set `inject = "clipboard"` in Settings → Injection or `warp-scribe-cli settings set inject clipboard`. The take records normally and copies the finished transcript once at stop; Windows `SendInput` and the Linux fcitx5 addon are never called, and the shortcut still uses its trigger hook. | Paste manually after the take. This also applies to history re-paste and `retry-last`; the injection pane hides live preedit/hold live and explains the mode. |
| Want the transcript on an overlay with Copy / New dictation and auto-collapse | Set `inject = "overlay"` (Settings → Injection → Overlay or `warp-scribe-cli settings set inject overlay`). It auto-copies once, shows the interactive result card, and collapses to a microphone button after `overlay_collapse_secs` (default 8 s). The microphone is visible at startup whenever overlay is selected and returns whenever the overlay is idle. Hover never opens it: click the idle microphone to start dictation, click a collapsed result microphone to expand the card again, on Windows drag the microphone to move it elsewhere on screen (Linux layer-shell drag is not implemented), and use New dictation to start a new take. | Type `overlay` or press Copy in the card. While overlay-mode dictation is preparing or recording, click the X at the far right of the active card to cancel that take immediately without transcribing or writing history; the overlay returns to its microphone. With the local Whisper engine, the `Transcribing…` card also shows an X to cancel a long finalisation without copying or writing history; the overlay then returns to its microphone. If the card never appears, check `show_popup = true` and the overlay status in `doctor`/Settings; the copy still happens when the overlay is hidden or unavailable. |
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
| Overlay disappears after about five seconds during a take | The five-second watchdog hid an overdue active card because no fresh core report (phase/status, partial, level or heartbeat) arrived; the core thread may be stalled. The core phase is untouched and a fresh report maps the card again. | Check `~/.warp/logs` for `overlay watchdog`; stop the take if needed and restart Warp Scribe from the tray. The tray and main window still show the last phase. |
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
| First-run setup says `Not ready yet` or keeps showing Continue setup | Finish requires the engine-specific cards: for `elevenlabs`, a key + addon (loaded or restart-needed) + generated snippet; for `whisper`, the verified local model + addon + snippet (Windows: model ready + platform readiness), with no key required. Skipping/finishing-not-ready never writes `onboarding.json`, so History shows Continue setup and Settings → General has Open setup. | Complete the missing cards (download the model in the card, verify a key, or `addon install` from the CLI); restart fcitx5 yourself if addon status says restart needed. Finishing once writes the marker and stops the launch flow. |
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
  --json`, and the generated snippet path check. For local-engine reports,
  `doctor --json` includes the `local_model` and `local_runtime` checks (paths
  and hashes only). Never include a transcript,
  an API key, an audio file, the model file or your private `settings.json` in
  a public issue.
- Warp Scribe is a separate app: its logs and troubleshooting steps touch only
  its own `~/.warp` files and user addon files.

## Reset and repair

To make Warp Scribe start with default settings, move the settings file aside
and restart the app:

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

The local Whisper model is separate from the rest of `~/.warp/scribe`: delete
`~/.warp/scribe/models/` to reclaim its ~0.8 GB (a `.part` download can also
be removed there). Local dictation then refuses until you download or place the
pinned file again; no settings, history, key or failed-take WAVs are affected.

To reinstall only the addon files, run `warp-scribe-cli addon uninstall` then
`warp-scribe-cli addon install`, and restart fcitx5 yourself. To check the
Key/right-alt setup after a repair, re-run `warp-scribe-cli doctor` and verify
the generated snippet still has the load line at the end of your Hyprland
config. The app never edits your compositor configuration.
