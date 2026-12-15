# ADR 0001 — User-local fcitx5 addon loading and coexistence (T03)

Status: accepted for the gate. The user-local route was proven on the isolated
fcitx5 5.1.24 instance and then, on 2026-12-15 with owner approval, installed
and verified on the live session bus; no system-directory write was made.

Date: 2026-12-15
Environment: Omarchy 4.6.1, Hyprland 0.57.2 (Lua config), fcitx5 5.1.24
(`/usr/lib/fcitx5`, `/usr/share/fcitx5`), systemd user manager,
`XDG_DATA_HOME=/home/engin/.local/share`.

## Context

Warp Scribe needs its own fcitx5 addon. The installed old
`omarchy-scribe` addon (`scribe_commit`, `/scribe`,
`io.github.omarchy.Scribe1`) must stay installed and working. The new addon
must be installable without root, without editing Hyprland configuration, and
without hard-coding the Omarchy service unit name.

On fcitx5 5.1.24 the user addon `.conf` directory
(`$XDG_DATA_HOME/fcitx5/addon`) is on the default data search path, but user
addon shared libraries are not: the default addon library directory is the
compiled-in `/usr/lib/fcitx5`. The loader reads `FCITX_ADDON_DIRS` from the
environment. Source check of fcitx5 5.1.24
(`src/lib/fcitx-utils/standardpaths_p_unix.cpp`): `addonDirs_` uses
`FCITX_ADDON_DIRS` when set and does **not** append the compiled-in addon
directory, so the environment value must list every directory that holds
addon libraries, including `/usr/lib/fcitx5`.

## Decision

The rootless route is:

- Addon id `warp_scribe_commit`, library `libwarp_scribe_commit.so`, D-Bus
  object `/warp_scribe`, interface
  `io.github.enginkirmaci.WarpScribe1` (T04 extends the interface with the
  focus-token methods).
- The app payload is `$XDG_DATA_HOME/warp-scribe/fcitx5/` (normally
  `~/.local/share/warp-scribe/fcitx5/`): the library plus
  `warp_scribe_commit.conf` (configured from the template into
  `.build/addon/warp_scribe_commit.conf`); `scripts/build-addon
  <bundle-root>` stages the same files under
  `<bundle-root>/share/warp-scribe/fcitx5/` and copies `LICENSE`/`NOTICE` to
  `<bundle-root>/share/warp-scribe/`.
- The app's user install (a later card) copies the payload's
  `warp_scribe_commit.conf` to `$XDG_DATA_HOME/fcitx5/addon/` and leaves the
  library in `$XDG_DATA_HOME/warp-scribe/fcitx5/`. That payload directory is
  added to the loader search path; it is not copied into a system directory.
- The loader environment is supplied by a user-owned systemd drop-in for the
  unit that owns the running fcitx5 process:
  `~/.config/systemd/user/<discovered-unit>.service.d/10-warp-scribe-addon.conf`:

  ```ini
  [Service]
  Environment=FCITX_ADDON_DIRS=/home/<user>/.local/share/warp-scribe/fcitx5:/usr/lib/fcitx5
  ```

  The app writes the absolute `$HOME` path (and preserves any existing
  `FCITX_ADDON_DIRS` entries discovered from the process). It must discover
  the unit instead of naming `omarchy-fcitx5.service` in code:

  1. Find the user's running `fcitx5` PID (`pgrep -u "$USER" -x fcitx5`).
  2. Read `/proc/<pid>/cgroup` and take the trailing `*.service` component
     (here `user@1000.service/app.slice/omarchy-fcitx5.service`).
  3. Confirm with `systemctl --user show -p Id -p MainPID -p FragmentPath
     -p DropInPaths <unit>` that `MainPID` is that PID.
  4. If the process is not in a systemd user `.service` unit, this route is
     unavailable; report the manual environment step and the admin fallback
     below instead of guessing a unit name.

  `systemctl --user daemon-reload` makes the drop-in visible; the service's
  configured restart (`Restart=always`, `RestartSec=2` on this desktop) then
  starts fcitx5 with the environment. The app never restarts fcitx5 itself;
  the owner restarts it (or logs out/in) when convenient.

## Read-only discovery on the live service

Commands run without changing anything (no `systemctl restart`, no drop-in
created, no files written under `~/.config` or `/usr`):

```sh
pid=$(pgrep -u "$USER" -x fcitx5 | head -1)                  # 2008
tr '\0' ' ' < /proc/$pid/cmdline
# /usr/bin/fcitx5 --replace --disable notificationitem
cat /proc/$pid/cgroup
# 0::/user.slice/user-1000.slice/user@1000.service/app.slice/omarchy-fcitx5.service
unit=$(sed -n 's#.*/\([^/]*\.service\)$#\1#p' /proc/$pid/cgroup)
systemctl --user show -p Id -p MainPID -p FragmentPath -p DropInPaths -p Restart "$unit"
# Id=omarchy-fcitx5.service
# MainPID=2008
# FragmentPath=/usr/lib/systemd/user/omarchy-fcitx5.service
# DropInPaths=
# Restart=always
ls -la "$HOME/.config/systemd/user/$unit.d"                  # does not exist
tr '\0' '\n' < /proc/$pid/environ | grep '^FCITX'            # none
systemctl --user show-environment | grep '^FCITX'            # none
cat "$(systemctl --user show -p FragmentPath --value "$unit")"
# [Service] Type=dbus, BusName=org.fcitx.Fcitx5,
# ExecStart=/usr/bin/fcitx5 --replace --disable notificationitem,
# Restart=always, RestartSec=2
```

The live service is a systemd user unit with `Restart=always`, no drop-ins
and no existing `FCITX_ADDON_DIRS`. A user drop-in is therefore honored on
its configured restart and needs no root.

## Isolated proof (no owner service change)

Because restarting the owner's fcitx5 is forbidden for this card, the route
was proven with an isolated fcitx5 5.1.24 process on a private D-Bus daemon:
scratch `HOME`, `XDG_*` and `XDG_RUNTIME_DIR`; a custom D-Bus config with no
service directories (so `org.fcitx.Fcitx5` activation cannot hide a failure);
and the same payload/conf layout as above. The old addon remains visible
because `/usr/share/fcitx5/addon` and `/usr/lib/fcitx5` stay on the search
paths. The evidence commands:

Exact commands for the isolated run (safe scratch `T`, no owner writes):

```sh
cmake -S addon -B .build/addon -DCMAKE_BUILD_TYPE=Release
cmake --build .build/addon
# [100%] Built target warp_scribe_commit  (libwarp_scribe_commit.so)

T=$(mktemp -d /tmp/ws-t03.XXXXXX); chmod 700 "$T"
mkdir -p "$T/home" "$T/run" "$T/config" "$T/data/fcitx5/addon" \
         "$T/data/warp-scribe/fcitx5" "$T/cache" "$T/state"
chmod 700 "$T/run"
install -m 0644 .build/addon/libwarp_scribe_commit.so "$T/data/warp-scribe/fcitx5/"
install -m 0644 .build/addon/warp_scribe_commit.conf "$T/data/fcitx5/addon/"
cat > "$T/bus.conf" <<EOF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path=$T/bus</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF
dbus-daemon --config-file="$T/bus.conf" --fork --print-address --print-pid > "$T/dbus.out"
export DBUS_SESSION_BUS_ADDRESS="$(sed -n '1p' "$T/dbus.out")"
export HOME="$T/home" XDG_CONFIG_HOME="$T/config" XDG_DATA_HOME="$T/data" \
       XDG_CACHE_HOME="$T/cache" XDG_STATE_HOME="$T/state" \
       XDG_RUNTIME_DIR="$T/run" XDG_DATA_DIRS=/usr/local/share:/usr/share \
       PATH=/usr/bin:/bin
unset WAYLAND_DISPLAY DISPLAY XDG_SESSION_TYPE XDG_CURRENT_DESKTOP
export FCITX_ADDON_DIRS="$XDG_DATA_HOME/warp-scribe/fcitx5:/usr/lib/fcitx5"
/usr/bin/fcitx5 --keep --disable notificationitem,classicui,kimpanel,wayland,waylandim,xcb,xim,fcitx4frontend,ibusfrontend,mozc,pinyin,chewing,hangul,table,unicode,emoji,quickphrase,fullwidth,spell,chttrans,cloudpinyin,pinyinhelper,punctuation,clipboard,notifications,virtualkeyboard > "$T/fcitx.log" 2>&1 &
FCITX_PID=$!
# wait until GetAddonsV2 answers, then:
gdbus introspect --address "$DBUS_SESSION_BUS_ADDRESS" \
  --dest org.fcitx.Fcitx5 --object-path /warp_scribe
gdbus introspect --address "$DBUS_SESSION_BUS_ADDRESS" \
  --dest org.fcitx.Fcitx5 --object-path /scribe
gdbus call --address "$DBUS_SESSION_BUS_ADDRESS" --dest org.fcitx.Fcitx5 \
  --object-path /controller --method org.fcitx.Fcitx.Controller1.GetAddonsV2
# Restart steps 2-4: kill $FCITX_PID and rerun fcitx5 with the same env,
# then without FCITX_ADDON_DIRS (step 3), then with FCITX_ADDON_DIRS set to
# only "$XDG_DATA_HOME/warp-scribe/fcitx5" (step 4).
kill "$FCITX_PID"; kill "$(sed -n '2p' "$T/dbus.out")"
```

Observed on the private bus (fcitx5 bus-name owner PID matched the isolated
fcitx5 PID in every positive step):

| Step | Environment | Observation |
|---|---|---|
| 1 | `FCITX_ADDON_DIRS=$T/data/warp-scribe/fcitx5:/usr/lib/fcitx5` | log: `Loaded addon keyboard`, `Loaded addon dbus`, `Loaded addon warp_scribe_commit`, `Loaded addon dbusfrontend`, `Loaded addon scribe_commit`; `Service name change: org.fcitx.Fcitx5` |
| 1 | same | `gdbus introspect ... /warp_scribe` lists `interface io.github.enginkirmaci.WarpScribe1` with `CommitString`/`SetPreedit` (T03-time minimal interface; T04 added the token methods and T14 added `Version`); `/scribe` still lists `io.github.omarchy.Scribe1` |
| 1 | same | `GetAddonsV2`: **32** addons (baseline without the user payload: 31); `warp_scribe_commit` and `scribe_commit` both present, `dbus`, `keyboard`, `dbusfrontend`, `waylandim` and all other system addons retained |
| 1 | same | `WarpScribe1.CommitString("") -> (false,)`, `Scribe1.CommitString("") -> (false,)` with no focused context |
| 2 | restart same environment | log again shows `Loaded addon warp_scribe_commit` and `Loaded addon scribe_commit`; both objects introspect |
| 3 | no `FCITX_ADDON_DIRS` (conf still present, env removed) | user `.conf` is found (`Could not locate library libwarp_scribe_commit.so for addon warp_scribe_commit`); `/warp_scribe` is `UnknownObject`; old `/scribe` still answers; addon count 31 |
| 4 | `FCITX_ADDON_DIRS` = user payload dir only (no `/usr/lib/fcitx5`) | `Could not locate library libdbus.so for addon dbus`, `Could not locate library libimselector.so`; fcitx5 never acquires `org.fcitx.Fcitx5` (`ServiceUnknown` with no activation); `/warp_scribe` and `/scribe` are unreachable |

The addon build has no root/user-system writes. A `-newer` marker check over
`/usr/lib/fcitx5` and `/usr/share/fcitx5/addon` after the run was empty; the
old system addon files still exist unchanged:

```text
-rwxr-xr-x 1 root root 50176 Dec 12 17:32 /usr/lib/fcitx5/libscribe_commit.so
-rw-r--r-- 1 root root   236 Dec 10 10:58 /usr/share/fcitx5/addon/scribe_commit.conf
```

`scripts/build-addon "$TMP_BUNDLE"` staged:

```text
share/warp-scribe/LICENSE
share/warp-scribe/NOTICE
share/warp-scribe/fcitx5/warp_scribe_commit.conf
share/warp-scribe/fcitx5/libwarp_scribe_commit.so
```

## Risks and limits

- `FCITX_ADDON_DIRS` replaces the compiled-in addon directory on 5.1.24.
  Omitting `/usr/lib/fcitx5` breaks `dbus`/`imselector` loading and the
  service never owns its bus name (proved in step 4). The installer must
  compute the system addon directory (here `/usr/lib/fcitx5`; prefer deriving
  it from the running process's loaded addon libraries, e.g.
  `/proc/<pid>/maps`, or preserving an existing `FCITX_ADDON_DIRS`) and keep
  it in the value. A different distro install directory needs the derived
  value, not a blind hard-code.
- The drop-in only applies when the installed fcitx5 is actually owned by a
  systemd user unit whose environment comes from that unit. On this desktop
  `/proc/<pid>/cgroup` and `MainPID` prove it is
  `omarchy-fcitx5.service`. If a session starts fcitx5 outside systemd
  (compositor/autostart), there is no unit drop-in to extend; the app must
  report that rather than edit a random unit. That case needs an owner-run
  session environment (or the admin fallback).
- An existing owner `FCITX_ADDON_DIRS` must be preserved/appended, not
  overwritten.
- The live owner service was initially untouched; the owner later approved the
  user-local install and fcitx5 restart (see the verification below).
- Old addon coexistence was shown by both objects being exported and both
  addon ids being listed; no shared id, path or interface collision exists.

## Live owner-assisted verification (completed 2026-12-15)

The owner approved `warp-scribe-cli addon install` and the fcitx5 restart.
`scripts/build-addon` staged the payload, `WARP_SCRIBE_ADDON_DIR=... addon
install` created only the four user-owned files listed below and ran
`systemctl --user daemon-reload`, then the owner-approved
`systemctl --user restart omarchy-fcitx5.service` restarted the unit (new
PID 2045595; drop-in present; `FCITX_ADDON_DIRS` includes the payload and
`/usr/lib/fcitx5`). `busctl --user introspect org.fcitx.Fcitx5 /warp_scribe`
showed `io.github.enginkirmaci.WarpScribe1` with `Version`, `GetFocusToken`,
`SetPreeditFor`, `CommitStringFor`, `CommitString`, `SetPreedit`; the old
`/scribe` object still showed `io.github.omarchy.Scribe1`; `GetAddonsV2`
listed both `warp_scribe_commit` and `scribe_commit`; `warp-scribe-cli addon
status` reported `installed`, `loaded: true`, `restart needed: false`; no
root-owned fcitx5 file changed.

Original owner-assisted steps (now performed):

1. Stage the payload to `~/.local/share/warp-scribe/fcitx5/` and copy
   `warp_scribe_commit.conf` to `~/.local/share/fcitx5/addon/` (user-owned
   writes only).
2. Discover the unit as above and create
   `~/.config/systemd/user/<unit>.service.d/10-warp-scribe-addon.conf` with
   the exact unit name from `/proc/<pid>/cgroup`, then
   `systemctl --user daemon-reload`.
3. With owner awareness, restart fcitx5 (e.g. `systemctl --user restart
   <unit>`; this is the owner's action, not the app's).
4. Verify:
   ```sh
   busctl --user introspect org.fcitx.Fcitx5 /warp_scribe
   busctl --user introspect org.fcitx.Fcitx5 /scribe
   busctl --user call org.fcitx.Fcitx5 /controller \
     org.fcitx.Fcitx.Controller1 GetAddonsV2
   ls -l /usr/lib/fcitx5 /usr/share/fcitx5/addon
   ```
   Expected: new interface at `/warp_scribe`, old interface at `/scribe`,
   addon listing includes both, `/usr` unchanged, and fcitx5 logs show both
   addons loaded and `Service name change: org.fcitx.Fcitx5`.
5. Then and only then record the live matrix in ADR 0002 (T04); typing into a
   real focused field needs the owner's desktop.

## Rollback

```sh
rm -f ~/.local/share/fcitx5/addon/warp_scribe_commit.conf
rm -f ~/.config/systemd/user/<discovered-unit>.service.d/10-warp-scribe-addon.conf
rmdir ~/.config/systemd/user/<discovered-unit>.service.d 2>/dev/null || true
rm -rf ~/.local/share/warp-scribe/fcitx5
systemctl --user daemon-reload
```

(Use the actual discovered unit name and remove only the Warp Scribe
drop-in; if other drop-ins exist, keep the directory.)

Proof wording: isolated step 3 removed only `FCITX_ADDON_DIRS` (the user
`.conf` was still present) and showed the observable rollback end state for
the loader: `/warp_scribe` is `UnknownObject`, the addon id is not listed
(addon count 31), while `/scribe` and all system addons remain. A full
rollback additionally removes the user `.conf` and payload, so the addon
metadata is gone too; the runtime result is the same as step 3. Step 2 showed
that restarting fcitx5 with `FCITX_ADDON_DIRS` including `/usr/lib/fcitx5`
reloads both the new and old addons; restoring the env/conf after a negative
step reproduces step 1/2. The test did not restart the owner's live service.

## Administrator fallback (only with explicit owner approval)

Only if the user-local route is rejected or a deployment has no user-owned
service mechanism: install the two files once as administrator into the
system fcitx5 directories and restart fcitx5:

```sh
sudo install -m 0644 libwarp_scribe_commit.so /usr/lib/fcitx5/libwarp_scribe_commit.so
sudo install -m 0644 warp_scribe_commit.conf /usr/share/fcitx5/addon/warp_scribe_commit.conf
```

That departs from the suite's per-user promise and was **not** done here;
it needs owner approval. The isolated proof shows this fallback is not
needed for loading itself — the user drop-in route is sufficient on this
desktop — but the live restart/drop-in verification remains owner-assisted.
