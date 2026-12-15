#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
#
# Isolated D-Bus contract test for the Warp Scribe fcitx5 addon (T04).
#
# Starts a private dbus-daemon WITHOUT service directories (so D-Bus activation
# cannot silently substitute a system fcitx5), an isolated fcitx5 process with
# scratch HOME/XDG directories, and drives the real addon through fake input
# contexts created by fcitx5's DBusFrontend. It never touches the owner's
# fcitx5 service, session bus, configuration, compositor or files under $HOME
# outside a temporary directory.
#
# Exit codes: 0 pass, 1 failure, 77 prerequisites missing (CTest SKIP).

import os
import re
import shutil
import subprocess
import sys
import tempfile
import time


def skip(reason):
    print("SKIP: " + reason)
    sys.exit(77)


def main():
    if len(sys.argv) != 3:
        print("usage: test_addon_dbus.py <libwarp_scribe_commit.so> <warp_scribe_commit.conf>", file=sys.stderr)
        return 2
    library, conf = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    if not os.path.isfile(library) or not os.path.isfile(conf):
        print(f"addon build products missing: {library} / {conf}", file=sys.stderr)
        return 2
    try:
        import dbus
        import dbus.mainloop.glib
        from gi.repository import GLib
    except Exception as exc:  # pragma: no cover - environment dependent
        skip("python3 dbus/gi modules unavailable: %s" % exc)
    fcitx5 = os.environ.get("WARP_SCRIBE_FCITX5") or shutil.which("fcitx5")
    dbus_daemon = os.environ.get("WARP_SCRIBE_DBUS_DAEMON") or shutil.which("dbus-daemon")
    if not fcitx5 or not dbus_daemon:
        skip("fcitx5 or dbus-daemon not installed")
    fcitx5 = os.path.abspath(fcitx5)
    dbus_daemon = os.path.abspath(dbus_daemon)

    # The compiled-in system addon directory differs between distributions
    # (/usr/lib/fcitx5 on Arch, /usr/lib/<triplet>/fcitx5 on Debian). Keep it
    # in the loader path while replacing nothing else.
    system_addon_dir = None
    candidates = [
        os.environ.get("WARP_SCRIBE_SYSTEM_ADDON_DIR"),
        "/usr/lib/fcitx5",
        "/usr/lib/x86_64-linux-gnu/fcitx5",
        "/usr/lib/aarch64-linux-gnu/fcitx5",
        "/usr/lib64/fcitx5",
    ]
    for candidate in candidates:
        if candidate and os.path.isfile(os.path.join(candidate, "libdbus.so")):
            system_addon_dir = candidate
            break
    if system_addon_dir is None:
        skip("system fcitx5 addon directory with libdbus.so not found")
    old_addon_installed = (
        os.path.isfile(os.path.join(system_addon_dir, "libscribe_commit.so"))
        and os.path.isfile("/usr/share/fcitx5/addon/scribe_commit.conf")
    )

    tmp = tempfile.mkdtemp(prefix="ws-addon-test.")
    os.chmod(tmp, 0o700)
    bus_proc = fcitx_proc = None
    bus = None
    events = []
    try:
        for sub in ("home", "run", "config", "cache", "state",
                    "data/fcitx5/addon", "data/warp-scribe/fcitx5"):
            os.makedirs(os.path.join(tmp, sub), exist_ok=True)
        os.chmod(os.path.join(tmp, "run"), 0o700)
        # Same user-local layout as ADR 0001: payload dir holds the library,
        # the user data addon dir holds only the .conf.
        shutil.copy(library, os.path.join(tmp, "data/warp-scribe/fcitx5/libwarp_scribe_commit.so"))
        shutil.copy(conf, os.path.join(tmp, "data/fcitx5/addon/warp_scribe_commit.conf"))
        bus_conf = os.path.join(tmp, "bus.conf")
        with open(bus_conf, "w", encoding="utf-8") as handle:
            handle.write(
                '<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"\n'
                ' "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">\n'
                "<busconfig>\n"
                "  <type>session</type>\n"
                f"  <listen>unix:path={tmp}/bus</listen>\n"
                "  <auth>EXTERNAL</auth>\n"
                '  <policy context="default">\n'
                '    <allow send_destination="*" eavesdrop="true"/>\n'
                '    <allow eavesdrop="true"/>\n'
                '    <allow own="*"/>\n'
                "  </policy>\n"
                "</busconfig>\n"
            )
        bus_proc = subprocess.Popen(
            [dbus_daemon, "--config-file=" + bus_conf, "--nofork", "--print-address"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        address = bus_proc.stdout.readline().strip()
        if not address:
            raise RuntimeError("private dbus-daemon printed no address: " + bus_proc.stderr.read())

        env = {
            "HOME": os.path.join(tmp, "home"),
            "XDG_CONFIG_HOME": os.path.join(tmp, "config"),
            "XDG_DATA_HOME": os.path.join(tmp, "data"),
            "XDG_CACHE_HOME": os.path.join(tmp, "cache"),
            "XDG_STATE_HOME": os.path.join(tmp, "state"),
            "XDG_RUNTIME_DIR": os.path.join(tmp, "run"),
            "XDG_DATA_DIRS": "/usr/local/share:/usr/share",
            "DBUS_SESSION_BUS_ADDRESS": address,
            "FCITX_ADDON_DIRS": os.path.join(tmp, "data/warp-scribe/fcitx5") + ":" + system_addon_dir,
            "PATH": "/usr/bin:/bin",
        }
        log_path = os.path.join(tmp, "fcitx.log")
        log_file = open(log_path, "w", encoding="utf-8")
        fcitx_proc = subprocess.Popen(
            [fcitx5, "--keep", "--disable",
             "notificationitem,classicui,kimpanel,wayland,waylandim,xcb,xim,"
             "fcitx4frontend,ibusfrontend,mozc,pinyin,chewing,hangul,table,"
             "unicode,emoji,quickphrase,fullwidth,spell,chttrans,cloudpinyin,"
             "pinyinhelper,punctuation,clipboard,notifications,virtualkeyboard"],
            stdout=log_file, stderr=subprocess.STDOUT, env=env, cwd=tmp,
        )

        dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
        bus = dbus.bus.BusConnection(address)

        def pump(ms=120):
            context = GLib.MainContext.default()
            end = time.time() + ms / 1000.0
            while time.time() < end:
                while context.pending():
                    context.iteration(False)
                time.sleep(0.004)

        # Wait for our isolated fcitx5 to own the bus name (no activation).
        ready = False
        for _ in range(100):
            if fcitx_proc.poll() is not None:
                raise RuntimeError("isolated fcitx5 exited early")
            try:
                bus.call_blocking(
                    "org.fcitx.Fcitx5", "/controller", "org.fcitx.Fcitx.Controller1",
                    "GetAddonsV2", "", [], timeout=0.5,
                )
                ready = True
                break
            except Exception:
                time.sleep(0.1)
        if not ready:
            raise RuntimeError("isolated fcitx5 did not acquire org.fcitx.Fcitx5")

        def signal_handler(*args, **kwargs):
            events.append((kwargs.get("path"), kwargs.get("member"), args))

        for name in ("CommitString", "UpdateFormattedPreedit", "UpdateClientSideUI",
                     "NotifyFocusOut", "CurrentIM"):
            bus.add_signal_receiver(
                signal_handler,
                signal_name=name,
                dbus_interface="org.fcitx.Fcitx.InputContext1",
                bus_name="org.fcitx.Fcitx5",
                path_keyword="path",
                member_keyword="member",
            )

        def call(obj, iface, method, sig="", args=None, timeout=3.0):
            return bus.call_blocking(
                "org.fcitx.Fcitx5", obj, iface, method, sig, args or [], timeout=timeout,
            )

        def addon(method, sig="", args=None):
            return call("/warp_scribe", "io.github.enginkirmaci.WarpScribe1", method, sig, args)

        def old_addon(method, sig="", args=None):
            return call("/scribe", "io.github.omarchy.Scribe1", method, sig, args)

        ic_iface = "org.fcitx.Fcitx.InputContext1"
        ic_counter = [0]

        def create_ic(capability=2 | 16):
            ic_counter[0] += 1
            program = f"ws-test-{ic_counter[0]}"
            result = call("/org/freedesktop/portal/inputmethod",
                          "org.fcitx.Fcitx.InputMethod1", "CreateInputContext",
                          "a(ss)", [[("program", program)]])
            path = str(result[0])
            if capability:
                call(path, ic_iface, "SetCapability", "t", [dbus.UInt64(capability)])
            return path

        def focus_in(path):
            call(path, ic_iface, "FocusIn")
            pump()

        def focus_out(path):
            call(path, ic_iface, "FocusOut")
            pump()

        def destroy_ic(path):
            call(path, ic_iface, "DestroyIC")
            pump()

        def clear_events():
            pump(40)
            events.clear()

        def pop_events():
            pump(140)
            out = list(events)
            events.clear()
            return out

        def for_path(path, out=None):
            return [(p, n, a) for (p, n, a) in (events if out is None else out) if p == path]

        def preedit_texts(out, path):
            texts = []
            for p, name, args in out:
                if p == path and name == "UpdateFormattedPreedit":
                    text = "".join(str(part[0]) for part in args[0])
                    texts.append(text)
            return texts

        def commits(out, path):
            return [str(args[0]) for p, name, args in out if p == path and name == "CommitString"]

        checks = []

        def check(condition, what):
            if not condition:
                raise AssertionError(what)
            checks.append(what)
            print("PASS:", what)

        # Interface discovery: the new addon is exported; on a host where the
        # old omarchy-scribe addon is installed, it must still answer too.
        new_xml = str(call("/warp_scribe", "org.freedesktop.DBus.Introspectable", "Introspect"))
        for method in ("Version", "GetFocusToken", "SetPreeditFor", "CommitStringFor",
                       "CommitString", "SetPreedit"):
            check(method in new_xml, f"/warp_scribe exports {method}")
        check("io.github.enginkirmaci.WarpScribe1" in new_xml, "new interface name is unique")
        if old_addon_installed:
            old_xml = str(call("/scribe", "org.freedesktop.DBus.Introspectable", "Introspect"))
            check("io.github.omarchy.Scribe1" in old_xml, "old addon interface still answers")
        else:
            print("SKIP: old /scribe addon is not installed on this host")
        with open(conf, encoding="utf-8") as handle:
            version_match = re.search(r"^Version=(\S+)$", handle.read(), re.MULTILINE)
        check(version_match is not None, "addon conf has a Version metadata entry")
        expected_version = version_match.group(1) if version_match else ""
        reported_version = str(addon("Version"))
        check(reported_version != "" and reported_version == expected_version,
              "D-Bus Version matches the app-derived conf version")

        # No focused input context: empty token, checked methods return false and
        # produce no client signal.
        clear_events()
        check(str(addon("GetFocusToken")) == "", "GetFocusToken() is empty with no focused context")
        check(bool(addon("SetPreeditFor", "ss", ["", "x"])) is False,
              "SetPreeditFor('', text) is false with no focus")
        check(bool(addon("CommitStringFor", "ss", ["", "x"])) is False,
              "CommitStringFor('', text) is false with no focus")
        check(bool(addon("SetPreeditFor", "ss", ["1", "x"])) is False,
              "SetPreeditFor(stale, text) is false with no focus")
        check(bool(addon("CommitStringFor", "ss", ["1", "x"])) is False,
              "CommitStringFor(stale, text) is false with no focus")
        check(pop_events() == [], "no client signal is emitted by failed calls with no focus")

        ic1 = create_ic()
        ic2 = create_ic()
        focus_in(ic1)
        clear_events()
        token1 = str(addon("GetFocusToken"))
        check(token1 != "", "GetFocusToken() is non-empty with focused context 1")
        check(str(addon("GetFocusToken")) == token1, "token is stable while focus stays on context 1")

        # Current token: preedit replaces only that context's own preedit.
        check(bool(addon("SetPreeditFor", "ss", [token1, "merhaba"])) is True,
              "SetPreeditFor(current token) returns true")
        out = pop_events()
        check(preedit_texts(out, ic1) == ["merhaba"], "current token sets preedit on its own context")
        check(for_path(ic2, out) == [], "setting preedit on context 1 does not touch context 2")

        check(bool(addon("SetPreeditFor", "ss", [token1, "merhaba dünya"])) is True,
              "SetPreeditFor(current token) replaces preedit")
        out = pop_events()
        check(preedit_texts(out, ic1) == ["merhaba dünya"],
              "only that context's Warp Scribe preedit is replaced")
        check(for_path(ic2, out) == [], "replacing preedit does not touch context 2")

        # Stale tokens and empty token must not touch the live preedit or any client.
        clear_events()
        check(bool(addon("SetPreeditFor", "ss", [token1 + "x", "bozuk"])) is False,
              "SetPreeditFor(modified token) is false")
        check(bool(addon("CommitStringFor", "ss", [token1 + "x", "bozuk"])) is False,
              "CommitStringFor(modified token) is false")
        check(bool(addon("SetPreeditFor", "ss", ["", "bozuk"])) is False,
              "SetPreeditFor(empty token) is false")
        check(bool(addon("CommitStringFor", "ss", ["", "bozuk"])) is False,
              "CommitStringFor(empty token) is false")
        check(pop_events() == [], "stale/empty tokens touch nothing while a preedit is active")

        # Commit clears the preedit BEFORE inserting; exactly one insertion.
        clear_events()
        check(bool(addon("CommitStringFor", "ss", [token1, "son metin"])) is True,
              "CommitStringFor(current token) returns true")
        out = pop_events()
        pre1 = preedit_texts(out, ic1)
        com1 = commits(out, ic1)
        check(pre1 == [""], "commit clears Warp Scribe's preedit first")
        check(com1 == ["son metin"], "commit inserts the text exactly once")
        preedit_index = next(i for i, e in enumerate(out) if e[1] == "UpdateFormattedPreedit")
        commit_index = next(i for i, e in enumerate(out) if e[1] == "CommitString")
        check(preedit_index < commit_index, "preedit clear precedes the commit signal")
        check(for_path(ic2, out) == [], "commit on context 1 does not touch context 2")

        # Empty text on the current token: clears preedit and no-op commit.
        clear_events()
        check(bool(addon("SetPreeditFor", "ss", [token1, "geçici"])) is True,
              "preedit set before empty-text checks")
        pop_events()
        check(bool(addon("SetPreeditFor", "ss", [token1, ""])) is True,
              "SetPreeditFor(current token, '') returns true")
        out = pop_events()
        check(preedit_texts(out, ic1) == [""], "SetPreeditFor(token, '') clears own preedit")
        check(bool(addon("CommitStringFor", "ss", [token1, ""])) is True,
              "CommitStringFor(current token, '') returns true")
        out = pop_events()
        check(commits(out, ic1) == [] and preedit_texts(out, ic1) == [],
              "empty-text commit inserts nothing and touches nothing")

        # Focus moves from context 1 to context 2: context 1's token is stale,
        # never commits into context 2, and context 2 has its own token.
        check(bool(addon("SetPreeditFor", "ss", [token1, "taşınmadan önce"])) is True,
              "preedit set on context 1 before focus move")
        out = pop_events()
        check(preedit_texts(out, ic1) == ["taşınmadan önce"],
              "preedit on context 1 is visible before the focus move")
        focus_out(ic1)
        out = pop_events()
        check("" in preedit_texts(out, ic1),
              "focus-out clears Warp Scribe's own preedit on the old context")
        check(any(p == ic1 and n == "NotifyFocusOut" for p, n, _ in out),
              "focus-out notification reaches the old context")
        clear_events()
        check(bool(addon("SetPreeditFor", "ss", [token1, "yanlış"])) is False,
              "SetPreeditFor(token) is false after its context loses focus")
        check(bool(addon("CommitStringFor", "ss", [token1, "yanlış"])) is False,
              "CommitStringFor(token) is false after its context loses focus")
        check(pop_events() == [], "no client is touched between focus-out and focus-in")
        focus_in(ic2)
        out = pop_events()
        check(for_path(ic1, out) == [], "new focus does not retarget the old context")
        token2 = str(addon("GetFocusToken"))
        check(token2 != "" and token2 != token1, "focus move yields a new non-empty token")
        clear_events()
        check(bool(addon("SetPreeditFor", "ss", [token1, "yanlış"])) is False,
              "SetPreeditFor(old token) is false after focus move")
        check(bool(addon("CommitStringFor", "ss", [token1, "yanlış"])) is False,
              "CommitStringFor(old token) is false after focus move")
        check(pop_events() == [], "old token never commits or preedits into the new field")
        check(bool(addon("SetPreeditFor", "ss", [token2, "ikinci"])) is True,
              "SetPreeditFor(new token) returns true")
        out = pop_events()
        check(preedit_texts(out, ic2) == ["ikinci"] and for_path(ic1, out) == [],
              "new token acts only on context 2")
        check(bool(addon("CommitStringFor", "ss", [token2, "ikinci metin"])) is True,
              "CommitStringFor(new token) returns true")
        out = pop_events()
        check(commits(out, ic2) == ["ikinci metin"] and for_path(ic1, out) == [],
              "commit on context 2 lands only in context 2")

        # Focus-out clears own preedit and invalidates the token.
        check(bool(addon("SetPreeditFor", "ss", [token2, "silinecek"])) is True,
              "preedit set before focus-out")
        pop_events()
        focus_out(ic2)
        out = pop_events()
        check("" in preedit_texts(out, ic2), "focus-out clears own preedit on context 2")
        check(any(p == ic2 and n == "NotifyFocusOut" for p, n, _ in out),
              "focus-out notification reaches context 2")
        clear_events()
        check(str(addon("GetFocusToken")) == "", "GetFocusToken() is empty after focus-out")
        check(bool(addon("SetPreeditFor", "ss", [token2, "x"])) is False,
              "SetPreeditFor(token) is false after its context loses focus")
        check(bool(addon("CommitStringFor", "ss", [token2, "x"])) is False,
              "CommitStringFor(token) is false after its context loses focus")
        check(pop_events() == [], "no client is touched after focus-out")

        # Returning to context 1 allocates a fresh token; the earlier token for
        # that same context stays stale.
        focus_in(ic1)
        clear_events()
        token1b = str(addon("GetFocusToken"))
        check(token1b != "" and token1b not in (token1, token2),
              "revisited context gets a fresh token")
        clear_events()
        check(bool(addon("SetPreeditFor", "ss", [token1, "eski"])) is False,
              "token from the earlier focus session is stale on the same context")
        check(bool(addon("CommitStringFor", "ss", [token1, "eski"])) is False,
              "commit with the earlier focus-session token is false")
        check(pop_events() == [], "earlier focus-session token touches nothing")
        check(bool(addon("SetPreeditFor", "ss", [token1b, "geri"])) is True,
              "fresh token works")
        pop_events()
        check(bool(addon("CommitStringFor", "ss", [token1b, "geri döndü"])) is True,
              "commit with fresh token works")
        out = pop_events()
        check(commits(out, ic1) == ["geri döndü"], "revisited context commits once")

        # Destroying a focused context invalidates its token; no client calls.
        ic3 = create_ic()
        focus_in(ic3)
        token3 = str(addon("GetFocusToken"))
        check(token3 != "", "token for context 3")
        check(bool(addon("SetPreeditFor", "ss", [token3, "yok"])) is True,
              "preedit on context 3")
        pop_events()
        destroy_ic(ic3)
        clear_events()
        check(bool(addon("SetPreeditFor", "ss", [token3, "x"])) is False,
              "SetPreeditFor(token) is false after context destruction")
        check(bool(addon("CommitStringFor", "ss", [token3, "x"])) is False,
              "CommitStringFor(token) is false after context destruction")
        check(pop_events() == [], "destroyed context token touches no client")

        # Old addon still works alongside the new one on the same context when
        # that addon is installed on the host.
        if old_addon_installed:
            focus_in(ic1)
            token1c = str(addon("GetFocusToken"))
            clear_events()
            check(bool(old_addon("CommitString", "s", ["eski eklenti"])) is True,
                  "old /scribe CommitString still answers true with focus")
            out = pop_events()
            check(commits(out, ic1) == ["eski eklenti"],
                  "old addon still commits to the focused context")
            check(commits(out, ic2) == [] and commits(out, ic3) == [],
                  "old addon commit stays on the focused context")
            clear_events()
            check(bool(addon("CommitStringFor", "ss", [token1c, "yeni eklenti"])) is True,
                  "new addon still works after an old-addon call")
            out = pop_events()
            check(commits(out, ic1) == ["yeni eklenti"],
                  "new addon commit lands once on the focused context")
        else:
            focus_in(ic1)
            token1c = str(addon("GetFocusToken"))
            clear_events()
            check(bool(addon("CommitStringFor", "ss", [token1c, "yeni eklenti"])) is True,
                  "new addon commit still works without an old addon")
            out = pop_events()
            check(commits(out, ic1) == ["yeni eklenti"],
                  "new addon commit lands once on the focused context")

        # Fcitx inactive (controller state, not a focused-input-context state):
        # the addon still commits to the focused context, like the old addon.
        call("/controller", "org.fcitx.Fcitx.Controller1", "Deactivate")
        pump()
        token_inactive = str(addon("GetFocusToken"))
        check(token_inactive != "", "token still available while fcitx is deactivated")
        clear_events()
        check(bool(addon("CommitStringFor", "ss", [token_inactive, "pasif"])) is True,
              "CommitStringFor works while fcitx is deactivated")
        out = pop_events()
        check(commits(out, ic1) == ["pasif"], "commit lands exactly once while fcitx is deactivated")
        call("/controller", "org.fcitx.Fcitx.Controller1", "Activate")
        pump()

        print(f"ALL {len(checks)} CHECKS PASSED")
        return 0
    except Exception as exc:
        print(f"FAILED: {exc}", file=sys.stderr)
        if "log_path" in locals() and os.path.exists(log_path):
            print("--- isolated fcitx5 log tail ---", file=sys.stderr)
            print("".join(open(log_path, encoding="utf-8", errors="replace").readlines()[-25:]), file=sys.stderr)
        return 1
    finally:
        if bus is not None:
            try:
                bus.close()
            except Exception:
                pass
        if fcitx_proc is not None and fcitx_proc.poll() is None:
            fcitx_proc.terminate()
            try:
                fcitx_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                fcitx_proc.kill()
        if bus_proc is not None and bus_proc.poll() is None:
            bus_proc.terminate()
            try:
                bus_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                bus_proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
