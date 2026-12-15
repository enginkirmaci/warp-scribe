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

-- Layout detection. Hyprland resolves a keysym bind against the leading
-- layout, while Omarchy's stock helper binds ISO_Level3_Shift whenever any
-- configured layout maps Right Alt to AltGr. Collect every configured
-- keyboard layout, but choose the branch from the leading layout:
--   "altgr": the leading layout maps Right Alt to ISO_Level3_Shift;
--   "mixed": the leading layout is not AltGr, another layout is;
--   "us":    no configured layout maps Right Alt to AltGr.
-- The mixed branch keeps the physical code:108 binding with long_press and
-- non_consuming so the leading layout still gets Right Alt and a quick AltGr
-- combination in another layout still types. XKB answers through xkbcli; the
-- device list is native Lua (no IPC).
local function configured_layouts()
    local all, seen = {}, {}
    local leading, fallback
    for _, device in ipairs(hl.get_devices()) do
        if device.type == "keyboard" and device.layout and device.layout ~= "" then
            local layouts = split_commas(device.layout)
            local variants = split_commas(device.variant)
            for i, layout in ipairs(layouts) do
                local variant = variants[i] or ""
                if layout ~= "" then
                    local key = layout .. "\0" .. variant
                    if not seen[key] then
                        seen[key] = true
                        all[#all + 1] = { layout, variant }
                    end
                end
            end
            local first_layout = layouts[1] or ""
            local first_variant = variants[1] or ""
            if first_layout ~= "" then
                if device.main and not leading then
                    leading = { first_layout, first_variant }
                elseif not fallback then
                    fallback = { first_layout, first_variant }
                end
            end
        end
    end
    return leading or fallback, all
end

local function layout_is_altgr(layout, variant)
    if layout == "us" and variant == "" then
        return false
    end
    if not (layout:match("^[%w_]+$") and variant:match("^[%w_-]*$")) then
        return false
    end
    local pipe = io.popen(
        "xkbcli compile-keymap --layout " .. layout .. " --variant '" .. variant
            .. "' </dev/null 2>/dev/null", "r")
    local keymaps = pipe and pipe:read("*a") or ""
    if pipe then
        pipe:close()
    end
    return keymaps:find("key <RALT>%s*{[^}]*ISO_Level3_Shift") ~= nil
end

local function right_alt_mode()
    if type(hl.get_devices) ~= "function" then
        return "us"
    end
    local leading, all = configured_layouts()
    if not leading then
        return "us"
    end
    local cache = {}
    local function check(layout, variant)
        local key = layout .. "\0" .. variant
        if cache[key] == nil then
            cache[key] = layout_is_altgr(layout, variant)
        end
        return cache[key]
    end
    local leading_altgr = check(leading[1], leading[2])
    local any_altgr = leading_altgr
    for _, entry in ipairs(all) do
        if check(entry[1], entry[2]) then
            any_altgr = true
        end
    end
    if leading_altgr then
        return "altgr"
    end
    if any_altgr then
        return "mixed"
    end
    return "us"
end

-- Set force_altgr to true/false to force the AltGr/US branch; nil detects it.
local force_altgr = nil
local alt_mode
if force_altgr == true then
    alt_mode = "altgr"
elseif force_altgr == false then
    alt_mode = "us"
else
    alt_mode = right_alt_mode()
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
if alt_mode == "altgr" then
    -- AltGr layouts: Right Alt types characters. The stock AltGr dictation
    -- pair is also removed; pressing and holding Right Alt alone past the
    -- repeat delay starts, and the press is non-consuming so AltGr+2 still
    -- types the layout character.
    hl.unbind("ISO_Level3_Shift")
    bind_hold("ISO_Level3_Shift",
        "Start Warp Scribe (AltGr hold)",
        "Stop Warp Scribe (AltGr hold)",
        { ignore_mods = true, long_press = true, non_consuming = true })
elseif alt_mode == "mixed" then
    -- Leading layout is not AltGr, but another configured layout is. Bind the
    -- physical Right Alt key (Hyprland matches keysym binds against the
    -- leading layout) with long_press + non_consuming so AltGr combinations
    -- in the other layout still type. Remove the stock ISO_Level3_Shift pair
    -- that Omarchy bound because one of the layouts was AltGr.
    hl.unbind("ISO_Level3_Shift")
    bind_hold("code:108",
        "Start Warp Scribe (Right Alt hold)",
        "Stop Warp Scribe (Right Alt hold)",
        { ignore_mods = true, long_press = true, non_consuming = true })
else
    bind_hold("code:108",
        "Start Warp Scribe (Right Alt hold)",
        "Stop Warp Scribe (Right Alt hold)",
        { ignore_mods = true })
end
