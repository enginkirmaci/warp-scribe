# warp-scribe — agent instructions

Read `../warp-suite/AGENTS.md` first for the suite rules. This file adds the
app-specific facts and the provenance rules that are easy to break.

## Licence and provenance

- Warp Scribe, its addon and its new scaffolding are **MIT**. The shared
  `warpui-kit-*` crates and `omarchy-scribe` are MIT and may be ported with
  their notices preserved. Existing GPL-3.0 app repositories are read for
  patterns only — never copy their code, assets or generated docs, and write
  this app's scripts, hooks, workflows and docs fresh.
- `omarchy-scribe` is read-only. Never modify, remove or reconfigure its
  files, its config or its service. Keep the new addon, D-Bus object and data
  names distinct from it.
- Preserve the MIT notice in `LICENSE` and `NOTICE`; the addon and release
  payload carry the same notice.

## Shape and boundaries

- One repository, no `[workspace]` table. Package `warp-scribe` builds the
  GPUI host (`src/main.rs`) and the console client
  (`src/bin/warp-scribe-cli.rs`); `crates/warp-scribe-core` is headless and
  must stay free of GPUI and application-library imports.
- The console client links the core directly and answers `--version` before
  any lock, log, window or core starts. Hold commands never auto-launch the
  app.
- The app is tray-first under `QuitMode::Explicit`; closing the main window
  leaves the process alive unless the close-to-tray setting says otherwise.
  Only the explicit quit path stops capture, flushes state, clears endpoints
  and exits.
- The app never edits `~/.config/hypr/*`, restarts fcitx5 on its own, or
  writes root-owned fcitx5 directories. The Right Alt snippet is generated
  for the owner to load; addon installation defaults to the user-local route.
- Data lives under `~/.warp/scribe` (and logs under `~/.warp/logs`). History
  stores text and metadata only — never audio paths. Successful audio is not
  retained; failed takes stay in the private spool for retry.

## Tests and tools

Tests never call the live API, the microphone, the user's fcitx5 or the
compositor. Use fake executables on `PATH`, local WebSocket/HTTP servers, a
peer-to-peer D-Bus fake, scratch `HOME`/XDG roots and headless GPUI probes.
Owner-assisted live checks are explicit manual steps recorded with their task;
they are not automated tests.

Useful checks from the app root:

```sh
cargo build --locked --bins
cargo test --locked
cargo test --locked -p warp-scribe-core
cargo fmt --all --check
cargo fmt --all --manifest-path crates/warp-scribe-core/Cargo.toml --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets -p warp-scribe-core -- -D warnings
python3 scripts/version.py check
```

Never hand-edit version numbers, generated assets or build output; the
pre-commit hook bumps the version and syncs the manifests/lock.
