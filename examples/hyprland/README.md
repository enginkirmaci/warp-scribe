# Hyprland Right Alt snippet

`warp-scribe.lua` is the standalone native Hyprland Lua push-to-talk binding
for Warp Scribe. It is the seed for the snippet the app generates under
`~/.warp/scribe/hyprland/warp-scribe.lua`; the app never edits
`~/.config/hypr/*`.

Load it once at the **end** of `~/.config/hypr/hyprland.lua`, after Omarchy's
defaults and your `bindings.lua`:

```lua
dofile(os.getenv("HOME") .. "/.warp/scribe/hyprland/warp-scribe.lua")
```

It uses only the native `hl` API (no `o.bind`/`o.bind_hold`, no Hyprland IPC),
removes the stock `ALT + Alt_R` dictation pair, and handles the US and AltGr
variants and a config reload mid-hold. The release/disable steps, the manual
check and the observed evidence are in
[`docs/adr/0003-right-alt-binding.md`](../../docs/adr/0003-right-alt-binding.md).

`test_warp_scribe.lua` loads the snippet with a stub `hl` API and virtual
filesystem; it never touches the live session:

```sh
lua examples/hyprland/test_warp_scribe.lua
```
