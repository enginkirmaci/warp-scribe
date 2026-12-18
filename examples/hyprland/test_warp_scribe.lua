-- SPDX-License-Identifier: MIT
--
-- Standalone stub test for examples/hyprland/warp-scribe.lua. It loads the
-- real snippet in a sandbox with a fake `hl` API and a virtual filesystem, so
-- it never touches the live Hyprland session, its config or the owner's files.
-- Run: lua examples/hyprland/test_warp_scribe.lua

local script_dir = arg[0]:match("^(.*)/[^/]+$") or "."
local snippet_path = script_dir .. "/warp-scribe.lua"

local failures = 0
local checks = 0

local function check(condition, what)
    checks = checks + 1
    if not condition then
        failures = failures + 1
        io.stderr:write("FAIL: " .. what .. "\n")
    end
end

local function deep_equal(a, b)
    if type(a) ~= type(b) then
        return false
    end
    if type(a) ~= "table" then
        return a == b
    end
    for key, value in pairs(a) do
        if not deep_equal(value, b[key]) then
            return false
        end
    end
    for key in pairs(b) do
        if a[key] == nil then
            return false
        end
    end
    return true
end

local function new_harness(options)
    local h = {
        binds = {},
        unbinds = {},
        execs = {},
        popen = {},
        files = options.files or {},
        env = {
            HOME = "/home/tester",
            XDG_RUNTIME_DIR = "/run/user/1000",
            HYPRLAND_INSTANCE_SIGNATURE = "instance",
            WARP_SCRIBE_CLI = options.cli or "/opt/warp scribe/warp-scribe-cli",
        },
    }
    local env = {
        ipairs = ipairs,
        pairs = pairs,
        tostring = tostring,
        type = type,
        table = table,
        os = {
            getenv = function(name)
                return h.env[name]
            end,
            remove = function(path)
                if h.files[path] == nil then
                    return nil, "no such file"
                end
                h.files[path] = nil
                return true
            end,
        },
        io = {
            open = function(path, mode)
                if mode == "w" then
                    h.files[path] = ""
                    return {
                        close = function() end,
                    }
                end
                if mode == "r" and h.files[path] ~= nil then
                    return {
                        read = function()
                            return h.files[path]
                        end,
                        close = function() end,
                    }
                end
                return nil
            end,
            popen = function(command, mode)
                h.popen[#h.popen + 1] = command
                local output = options.keymap_output or ""
                return {
                    read = function()
                        return output
                    end,
                    close = function() end,
                }
            end,
        },
        hl = {
            get_devices = function()
                return options.devices or {
                    { type = "keyboard", layout = "us", variant = "" },
                }
            end,
            unbind = function(key)
                h.unbinds[#h.unbinds + 1] = key
            end,
            bind = function(key, callback, opts)
                h.binds[#h.binds + 1] = { key = key, callback = callback, opts = opts or {} }
                return { remove = function() end }
            end,
            exec_cmd = function(command)
                h.execs[#h.execs + 1] = command
            end,
        },
    }
    if options.shortcut then
        local source_file = io.open(snippet_path, "r")
        assert(source_file, "cannot read the snippet")
        local source = source_file:read("*a")
        source_file:close()
        local marker = 'local custom_shortcut = "" -- WARP_SCRIBE_SHORTCUT'
        assert(source:find(marker, 1, true), "snippet has the generated-shortcut marker")
        source = source:gsub(
            "local custom_shortcut = \"\" %-%- WARP_SCRIBE_SHORTCUT",
            'local custom_shortcut = "' .. options.shortcut .. '" -- WARP_SCRIBE_SHORTCUT',
            1)
        assert(load(source, "@" .. snippet_path, "t", env))()
    else
        assert(loadfile(snippet_path, "t", env))()
    end
    h.env = env
    return h
end

local function find_bind(h, index)
    return h.binds[index]
end

local function test_us_variant()
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
    })
    check(deep_equal(h.unbinds, { "ALT + Alt_R", "code:108" }),
        "US variant unbinds stock ALT+Alt_R pair and any code:108 bind")
    check(#h.binds == 2, "US variant registers exactly two binds")
    local press, release = find_bind(h, 1), find_bind(h, 2)
    check(press.key == "code:108", "US press binds physical Right Alt (code:108)")
    check(release.key == "code:108", "US release binds the same key")
    check(press.opts.ignore_mods == true, "US press ignores modifiers")
    check(press.opts.release ~= true, "US press is not a release bind")
    check(press.opts.long_press ~= true, "US press fires immediately (no long_press)")
    check(press.opts.non_consuming ~= true, "US press keeps the stock consuming press")
    check(release.opts.release == true and release.opts.transparent == true
        and release.opts.ignore_mods == true and release.opts.non_consuming == true,
        "US release has release/transparent/ignore_mods/non_consuming")
    check(release.opts.long_press == nil, "US release does not inherit long_press")
    check(#h.execs == 0, "loading without a held marker runs no command")
    check(#h.popen == 0, "US layout does not need xkbcli")

    local marker = "/run/user/1000/hypr/instance/warp-scribe-held-code_108"
    press.callback()
    check(#h.execs == 1 and h.execs[1] == "'/opt/warp scribe/warp-scribe-cli' start",
        "US press runs the installed CLI with start (path quoted)")
    check(h.files[marker] ~= nil, "US press writes the hold marker")
    press.callback()
    check(#h.execs == 1, "a duplicate press does not start twice")
    release.callback()
    check(#h.execs == 2 and h.execs[2] == "'/opt/warp scribe/warp-scribe-cli' stop",
        "US release runs the installed CLI with stop")
    check(h.files[marker] == nil, "US release removes the hold marker")
    release.callback()
    check(#h.execs == 2, "a second release without press does not stop twice")
end

local function test_reload_mid_hold()
    local marker = "/run/user/1000/hypr/instance/warp-scribe-held-code_108"
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        files = { [marker] = "" },
    })
    check(#h.execs == 1 and h.execs[1] == "'/opt/warp scribe/warp-scribe-cli' stop",
        "reload mid-hold sends the missing stop")
    check(h.files[marker] == nil, "reload mid-hold removes the stale marker")
    local press, release = find_bind(h, 1), find_bind(h, 2)
    release.callback()
    check(#h.execs == 1, "release after reload does not send a second stop")
    press.callback()
    check(#h.execs == 2 and h.execs[2] == "'/opt/warp scribe/warp-scribe-cli' start",
        "a fresh press after reload starts again")
    check(h.files[marker] ~= nil, "fresh press after reload writes the marker")
    release.callback()
    check(#h.execs == 3 and h.execs[3] == "'/opt/warp scribe/warp-scribe-cli' stop",
        "release after reload stop ends the new take")
end

local function test_altgr_variant()
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        devices = {
            { type = "pointer", name = "mouse" },
            { type = "keyboard", layout = "tr", variant = "" },
            { type = "keyboard", layout = "us", variant = "" },
        },
        keymap_output = "key <RALT> {\n type= \"ONE_LEVEL\",\n symbols[1]= [ ISO_Level3_Shift ]\n};",
    })
    check(#h.popen == 1 and h.popen[1]:find("xkbcli compile-keymap --layout tr", 1, true) ~= nil,
        "AltGr detection asks xkbcli about the tr layout")
    check(deep_equal(h.unbinds, { "ALT + Alt_R", "code:108", "ISO_Level3_Shift" }),
        "AltGr variant unbinds stock pair, code:108 and stock AltGr bind")
    check(#h.binds == 2, "AltGr variant registers exactly two binds")
    local press, release = find_bind(h, 1), find_bind(h, 2)
    check(press.key == "ISO_Level3_Shift" and release.key == "ISO_Level3_Shift",
        "AltGr variant binds ISO_Level3_Shift press and release")
    check(press.opts.ignore_mods == true and press.opts.long_press == true
        and press.opts.non_consuming == true,
        "AltGr press ignores modifiers, is long_press and non_consuming")
    check(release.opts.release == true and release.opts.transparent == true
        and release.opts.ignore_mods == true and release.opts.non_consuming == true
        and release.opts.long_press == nil,
        "AltGr release has release/transparent/ignore_mods/non_consuming and no long_press")

    local marker = "/run/user/1000/hypr/instance/warp-scribe-held-ISO_Level3_Shift"
    press.callback()
    check(#h.execs == 1 and h.execs[1] == "'/opt/warp scribe/warp-scribe-cli' start",
        "AltGr press starts once")
    check(h.files[marker] ~= nil, "AltGr press writes the hold marker")
    release.callback()
    check(#h.execs == 2 and h.execs[2] == "'/opt/warp scribe/warp-scribe-cli' stop",
        "AltGr release stops once")
    check(h.files[marker] == nil, "AltGr release removes the marker")
end

local function test_mixed_layout_leading_us()
    -- "us,tr" with US leading: Hyprland resolves binds against the leading
    -- layout, so the snippet must keep the physical code:108 binding instead
    -- of dropping it for ISO_Level3_Shift. The press still carries
    -- long_press/non_consuming so AltGr combinations in the tr layout type.
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        devices = {
            { type = "keyboard", layout = "us,tr", variant = "" },
        },
        keymap_output = "key <RALT> { [ ISO_Level3_Shift ] };",
    })
    check(#h.popen == 1 and h.popen[1]:find("xkbcli compile-keymap --layout tr", 1, true) ~= nil,
        "mixed us,tr asks xkbcli about the non-leading tr layout")
    check(deep_equal(h.unbinds, { "ALT + Alt_R", "code:108", "ISO_Level3_Shift" }),
        "mixed us,tr removes stock pair, code:108 and stock AltGr bind")
    check(#h.binds == 2, "mixed us,tr registers exactly two binds")
    local press, release = find_bind(h, 1), find_bind(h, 2)
    check(press.key == "code:108" and release.key == "code:108",
        "mixed us,tr with US leading keeps the code:108 binding")
    check(press.opts.ignore_mods == true and press.opts.long_press == true
        and press.opts.non_consuming == true,
        "mixed press is long_press/non_consuming so tr AltGr combos still type")
    check(release.opts.release == true and release.opts.transparent == true
        and release.opts.ignore_mods == true and release.opts.non_consuming == true
        and release.opts.long_press == nil,
        "mixed release has release/transparent/ignore_mods/non_consuming and no long_press")

    local marker = "/run/user/1000/hypr/instance/warp-scribe-held-code_108"
    press.callback()
    check(#h.execs == 1 and h.execs[1] == "'/opt/warp scribe/warp-scribe-cli' start",
        "mixed us,tr press starts once")
    check(h.files[marker] ~= nil, "mixed us,tr press writes the hold marker")
    release.callback()
    check(#h.execs == 2 and h.execs[2] == "'/opt/warp scribe/warp-scribe-cli' stop",
        "mixed us,tr release stops once")
    check(h.files[marker] == nil, "mixed us,tr release removes the marker")
end

local function test_custom_shortcut_variant()
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        shortcut = "CTRL + SHIFT + Space",
    })
    check(#h.unbinds == 0,
        "a custom shortcut leaves Right Alt and the stock bindings untouched")
    check(#h.binds == 2, "custom shortcut registers exactly press and release")
    local press, release = find_bind(h, 1), find_bind(h, 2)
    check(press.key == "CTRL + SHIFT + Space" and release.key == "CTRL + SHIFT + Space",
        "custom shortcut uses the generated Hyprland key string")
    check(press.opts.description == "Warp Scribe shortcut: CTRL + SHIFT + Space",
        "custom press carries a description")
    check(press.opts.ignore_mods == nil and press.opts.non_consuming == nil
        and press.opts.long_press == nil,
        "custom press requires its modifiers and consumes the trigger")
    check(release.opts.release == true and release.opts.ignore_mods == true
        and release.opts.transparent == false and release.opts.non_consuming == false
        and release.opts.long_press == nil,
        "custom release consumes the trigger and fires even if modifiers changed")
    check(#h.execs == 0, "custom shortcut loading runs no command")
    press.callback()
    check(#h.execs == 1 and h.execs[1] == "'/opt/warp scribe/warp-scribe-cli' start",
        "custom press runs start once")
    press.callback()
    check(#h.execs == 1, "custom duplicate press does not start twice")
    release.callback()
    check(#h.execs == 2 and h.execs[2] == "'/opt/warp scribe/warp-scribe-cli' stop",
        "custom release runs stop once")
    release.callback()
    check(#h.execs == 2, "custom second release without press does not stop twice")
end

local function test_mixed_layout_leading_altgr()
    -- "tr,us" with AltGr leading: the AltGr branch is correct, and the
    -- leading layout is what decides it.
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        devices = {
            { type = "keyboard", layout = "tr,us", variant = "" },
        },
        keymap_output = "key <RALT> { [ ISO_Level3_Shift ] };",
    })
    check(#h.popen == 1 and h.popen[1]:find("xkbcli compile-keymap --layout tr", 1, true) ~= nil,
        "mixed tr,us asks xkbcli about the leading tr layout")
    check(deep_equal(h.unbinds, { "ALT + Alt_R", "code:108", "ISO_Level3_Shift" }),
        "mixed tr,us unbinds stock pair, code:108 and stock AltGr bind")
    local press, release = find_bind(h, 1), find_bind(h, 2)
    check(press.key == "ISO_Level3_Shift" and release.key == "ISO_Level3_Shift",
        "mixed tr,us with AltGr leading binds ISO_Level3_Shift")
    check(press.opts.long_press == true and press.opts.non_consuming == true,
        "mixed tr,us AltGr press stays long_press/non_consuming")
end

local function test_mixed_layout_without_altgr_uses_us_branch()
    -- A second non-US layout that still maps Right Alt to Alt_R must not
    -- select the mixed or AltGr branch.
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        devices = {
            { type = "keyboard", layout = "us,tr", variant = "" },
        },
        keymap_output = "key <RALT> { [ Alt_R ] };",
    })
    check(#h.popen == 1 and h.popen[1]:find("--layout tr", 1, true) ~= nil,
        "us,tr without AltGr still asks xkbcli about tr")
    check(deep_equal(h.unbinds, { "ALT + Alt_R", "code:108" }),
        "us,tr without AltGr unbinds only the stock pair and code:108")
    local press = find_bind(h, 1)
    check(press.key == "code:108" and press.opts.long_press ~= true
        and press.opts.non_consuming ~= true,
        "us,tr without AltGr keeps the fast consuming US press")
end

local function test_multiple_keyboards_prefer_main_leading_layout()
    local h = new_harness({
        cli = "/opt/warp scribe/warp-scribe-cli",
        devices = {
            { type = "keyboard", layout = "us,tr", variant = "" },
            { type = "keyboard", layout = "tr,us", variant = "", main = true },
        },
        keymap_output = "key <RALT> { [ ISO_Level3_Shift ] };",
    })
    check(#h.popen == 1 and h.popen[1]:find("--layout tr", 1, true) ~= nil,
        "main keyboard leading layout decides xkbcli lookup")
    check(deep_equal(h.unbinds, { "ALT + Alt_R", "code:108", "ISO_Level3_Shift" }),
        "main keyboard with AltGr leading uses the AltGr branch")
    local press = find_bind(h, 1)
    check(press.key == "ISO_Level3_Shift",
        "main keyboard tr,us binds ISO_Level3_Shift")
end

test_us_variant()
test_reload_mid_hold()
test_altgr_variant()
test_mixed_layout_leading_us()
test_custom_shortcut_variant()
test_mixed_layout_leading_altgr()
test_mixed_layout_without_altgr_uses_us_branch()
test_multiple_keyboards_prefer_main_leading_layout()

if failures > 0 then
    io.stderr:write(failures .. " failure(s) out of " .. checks .. " checks\n")
    os.exit(1)
end
print("warp-scribe Hyprland snippet stub test: all " .. checks .. " checks passed")
