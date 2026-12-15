# Warp Scribe

Live dictation at the cursor for Linux, built on ElevenLabs Scribe.

**Status:** implementation has started from the warp-scribe plan. The
repository currently contains the MIT scaffold, the headless core crate and
the two binary targets; the app shell and parity features are landing task by
task.

## Shape

- `warp-scribe` — the tray-first GPUI application.
- `warp-scribe-cli` — the console client of the running core.
- `crates/warp-scribe-core` — the headless core: settings and key store,
  Scribe provider, audio capture and spool, input routing and the local
  controller. It has no GPUI dependency.

## Data

User-owned state lives under `~/.warp/scribe`; logs share `~/.warp/logs`.
The app never writes a Hyprland configuration, never installs the addon
system-wide on the user-local route, and never modifies `omarchy-scribe`.

## Development

The app is MIT licensed; portions derived from `omarchy-scribe` retain that
project's MIT notice (see [LICENSE](LICENSE) and [NOTICE](NOTICE)).

```sh
cargo build --locked --bins
cargo test --locked
cargo fmt --all --check
cargo fmt --all --manifest-path crates/warp-scribe-core/Cargo.toml --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets -p warp-scribe-core -- -D warnings
python3 scripts/version.py check
```

On Linux the app builds against the sibling `warp-suite` kits when linked as
`warp-suite/apps/warp-scribe`; standalone it uses the pinned kit tag.
