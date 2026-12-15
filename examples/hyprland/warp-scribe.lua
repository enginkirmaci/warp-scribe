-- SPDX-License-Identifier: MIT
--
-- Warp Scribe — standalone native Hyprland Right Alt push-to-talk binding.
--
-- Load this file AFTER Omarchy's defaults and the personal bindings, at the
-- END of ~/.config/hypr/hyprland.lua:
--
--   dofile(os.getenv("HOME") .. "/.warp/scribe/hyprland/warp-scribe.lua")
--
-- Uses only the native Hyprland Lua API (`hl.unbind`, `hl.bind`,
-- `hl.exec_cmd`, `hl.get_devices`). There is no Omarchy `o.bind`/`o.bind_hold`
-- helper and no Hyprland IPC (`hyprctl`, sockets). This file never writes a
-- Hyprland config. The app generates the installed copy; this is the seed.

-- Installed console client. A generated snippet replaces this with the
-- absolute installed path; the environment override is for the manual gate
-- with a harmless start/stop logger.
local cli = os.getenv("WARP_SCRIBE_CLI")
if not cli or cli == "" then
    cli = (os.getenv("HOME") or "") .. "/.local/bin/warp-scribe-cli"
end

local function shell_quote(value)
    return "'" .. tostring(value):gsub("'", "'\\''") .. "'"
end

local start_command = shell_quote(cli) .. " start"
local stop_command = shell_quote(cli) .. " stop"

local function split_commas(value)
    local out = {}
    for item in ((value or "") .. ","):gmatch("([^,]*),") do
        out[#out + 1] = item
    end
    return out
end

-- Whether Right Alt types characters as AltGr on any keyboard layout
-- currently configured in Hyprland. XKB says so through xkbcli; the device
-- list comes from the native Lua API, not IPC. Only layout names that XKB
-- could know reach the command line.
local function right_alt_is_altgr()
    if type(hl.get_devices) ~= "function" then
        return false
    end
    local commands, seen = {}, {}
    for _, device in ipairs(hl.get_devices()) do
        if device.type == "keyboard" and device.layout and device.layout ~= "" then
            local layouts = split_commas(device.layout)
            local variants = split_commas(device.variant)
            for i, layout in ipairs(layouts) do
                local variant = variants[i] or ""
                local key = layout .. "\0" .. variant
                if not seen[key]
                    and not (layout == "us" and variant == "")
                    and layout:match("^[%w_]+$")
                    and variant:match("^[%w_-]*$") then
                    seen[key] = true
                    commands[#commands + 1] = "xkbcli compile-keymap --layout " .. layout
                        .. " --variant '" .. variant .. "' </dev/null 2>/dev/null"
                end
            end
        end
    end
    if #commands == 0 then
        return false
    end
    local pipe = io.popen(table.concat(commands, "; "), "r")
    local keymaps = pipe and pipe:read("*a") or ""
    if pipe then
        pipe:close()
    end
    return keymaps:find("key <RALT>%s*{[^}]*ISO_Level3_Shift") ~= nil
end

-- Set this to true/false to force a variant (for testing); nil detects it.
local force_altgr = nil
local altgr = force_altgr
if altgr == nil then
    altgr = right_alt_is_altgr()
end

local function runtime_dir()
    local runtime = os.getenv("XDG_RUNTIME_DIR")
    local signature = os.getenv("HYPRLAND_INSTANCE_SIGNATURE")
    if not runtime or runtime == "" or not signature or signature == "" then
        return nil
    end
    return runtime .. "/hypr/" .. signature
end

local function marker_path(key)
    local dir = runtime_dir()
    if not dir then
        return nil
    end
    return dir .. "/warp-scribe-held-" .. key:gsub("[^%w]", "_")
end

-- Hyprland starts a fresh Lua state on every config reload. The marker file
-- in this instance's runtime directory records that a press was seen; if it
-- still exists when this file is loaded, the previous state never saw the
-- release, so send the missing stop now instead of leaving a recording stuck.
local function bind_hold(key, press_description, release_description, press_options)
    local marker = marker_path(key)
    local held = false

    local function stop()
        if marker then
            os.remove(marker)
        end
        hl.exec_cmd(stop_command)
    end

    if marker and os.remove(marker) then
        hl.exec_cmd(stop_command)
    end

    hl.bind(key, function()
        if held then
            return
        end
        held = true
        if marker then
            local file = io.open(marker, "w")
            if file then
                file:close()
            end
        end
        hl.exec_cmd(start_command)
    end, press_options)

    -- A plain release bind is skipped once another key or mouse button is
    -- released, or a modifier changes, during the hold. The release half is
    -- transparent, ignores modifiers, is non-consuming, and runs only after
    -- its own press did. It has no repeating/long_press/click/drag options.
    hl.bind(key, function()
        if not held then
            return
        end
        held = false
        stop()
    end, {
        description = release_description,
        release = true,
        transparent = true,
        ignore_mods = true,
        non_consuming = true,
    })
end

-- Remove the stock Omarchy dictation pair first (both press and release share
-- this display key), and any previous physical Right Alt binding, so
-- omarchy-dictation cannot also start or stop and nothing shadows this pair.
hl.unbind("ALT + Alt_R")
hl.unbind("code:108")

-- Hyprland 0.57 resolves a bind whose trigger is the sided-modifier name
-- Alt_R unreliably (the stock "ALT + Alt_R" bind can silently never fire on
-- some keyboards; see Omarchy issue #21787). A keycode bind on the physical
-- Right Alt key (XKB keycode 108 / evdev code 100) matches reliably on the US
-- layout and still works when other modifiers are held.
if altgr then
    -- AltGr layouts: Right Alt types characters. The stock AltGr dictation
    -- pair is also removed; pressing and holding Right Alt alone past the
    -- repeat delay starts, and the press is non-consuming so AltGr+2 still
    -- types the layout character.
    hl.unbind("ISO_Level3_Shift")
    bind_hold("ISO_Level3_Shift",
        "Start Warp Scribe (AltGr hold)",
        "Stop Warp Scribe (AltGr hold)",
        { ignore_mods = true, long_press = true, non_consuming = true })
else
    bind_hold("code:108",
        "Start Warp Scribe (Right Alt hold)",
        "Stop Warp Scribe (Right Alt hold)",
        { ignore_mods = true })
end
