Warp Scribe for Windows
=======================

Warp Scribe is a tray-first dictation app with a headless core and a console
client. This folder is the portable Windows build; the Windows slice targets
Windows 11 on x64 (ARM64 is not part of it).

Contents
--------

  warp-scribe.exe       the GUI app: tray, overlay, main window
  warp-scribe-cli.exe   the console client (start, stop, toggle, status, quit,
                        doctor, history, settings and the other CLI commands)
  LICENSE, NOTICE       the MIT licence and provenance notices
  warp-scribe.ico       the app icon

Portable use
------------

Run warp-scribe.exe. No installer and no administrator rights are needed; the
folder can be moved or deleted as a whole. A terminal can run the console
client from the same folder, for example:

  warp-scribe-cli.exe --version
  warp-scribe-cli.exe doctor

Warp Scribe creates its own state on first run under
%USERPROFILE%\.warp\scribe (settings.json, history.json, onboarding.json,
api-key and transient recordings). It never reads or imports old
omarchy-scribe data. No settings file is seeded here, so an upgrade never
overwrites your settings or API key.

Optional installer
------------------

When a release includes warp-scribe-<version>-setup-x64.exe, the Inno Setup
installer installs for the current user only, under
%LOCALAPPDATA%\Programs\Warp Scribe, adds a Warp Scribe shortcut to the Start
Menu and installs the same two executables, notices and icon. It needs no
administrator rights. Uninstall it from Windows Settings > Apps, or use the
Start Menu uninstall shortcut.

Linux-only pieces
-----------------

The fcitx5 addon (warp_scribe_commit) and the Hyprland Right Alt snippet are
Linux-only and are not part of this Windows build. Windows uses its own native
input, audio, tray, overlay and notification backends.

Unsigned builds
---------------

The executables and installer are not code-signed unless a release notes
otherwise, so Windows SmartScreen may warn when you first run them.
