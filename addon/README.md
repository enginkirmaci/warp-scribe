# Warp Scribe fcitx5 addon

`warp_scribe_commit` / `libwarp_scribe_commit.so` is Warp Scribe's own fcitx5
module (D-Bus object `/warp_scribe`, interface
`io.github.enginkirmaci.WarpScribe1`). It is separate from the old
`omarchy-scribe` addon at `/scribe`, which is never modified.

## Build and test

Requires fcitx5 5.1.x headers/core/dbus CMake packages and a C++17 compiler:

```sh
cmake -S addon -B .build/addon -DCMAKE_BUILD_TYPE=Release
cmake --build .build/addon
ctest --test-dir .build/addon --output-on-failure
```

The addon version is read from `../version.toml` (or supplied with
`-DWARP_SCRIBE_VERSION=x.y.z`); `warp_scribe_commit.conf` is configured from
the template into the build directory and the D-Bus `Version` method reports
the same value.

To stage the release/suite payload (library, conf, LICENSE, NOTICE):

```sh
scripts/build-addon <bundle-root>
# writes <bundle-root>/share/warp-scribe/{fcitx5/*,LICENSE,NOTICE}
```

The default `cmake --install --prefix <bundle-root>` produces the same payload
layout. Installing into system fcitx5 directories is an explicit,
owner-approved administrator fallback only:
`cmake --install ... -DWARP_SCRIBE_ADDON_SYSTEM_INSTALL=ON` (configure-time).

`tests/test_addon_dbus.py` starts an isolated fcitx5 on a private,
non-activating D-Bus daemon with scratch `HOME`/XDG and drives the real addon
through fcitx5's DBusFrontend input contexts. It never touches the owner's
service, bus, compositor or config. It skips (CTest code 77) when fcitx5,
dbus-daemon or python3-dbus/gi are unavailable.

## CI job and app metadata (landed; lead-owned files)

`.github/workflows/ci.yml` and `app.toml` are lead-owned. The workflow carries
the `fcitx5 addon` job below (Ubuntu 24.04 has fcitx5 5.1.7; Arch has 5.1.24,
as verified locally), and `app.toml` declares the build hook:

```yaml
  addon:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      - name: Install fcitx5 5.1.x headers
        run: |
          sudo apt-get update
          sudo apt-get install -y --no-install-recommends \
            cmake g++ fcitx5 fcitx5-modules fcitx5-modules-dev \
            libfcitx5core-dev libfcitx5utils-dev libfcitx5config-dev \
            dbus python3-dbus python3-gi
          fcitx5 --version
      - name: Build and test the addon
        run: |
          cmake -S addon -B build/addon -DCMAKE_BUILD_TYPE=Release
          cmake --build build/addon
          ctest --test-dir build/addon --output-on-failure
```

```toml
# app.toml
linux_extra_build = "scripts/build-addon"
```

The hook receives one argument: the bundle root. It writes only
`share/warp-scribe/{fcitx5,LICENSE,NOTICE}` under that root and the gitignored
`.build/addon`; it never writes system directories.
