//! Hyprland Right Alt snippet generation and the one owner-owned load line.
//!
//! The executable Lua text is the same snippet the T05 gate stub-tested in
//! `examples/hyprland/warp-scribe.lua`; generation only replaces the fallback
//! `cli` path with the installed console binary. The snippet still accepts
//! `WARP_SCRIBE_CLI` for the documented manual gate, and it detects the
//! US/AltGr/mixed layout at load time without Hyprland IPC.
//!
//! The app writes the generated copy under `~/.warp/scribe/hyprland/` and
//! never touches `~/.config/hypr/`. The owner adds [`HYPRLAND_LOAD_LINE`] to
//! the end of `hyprland.lua` and reloads Hyprland.

use std::fs;
use std::io;
use std::path::Path;

use thiserror::Error;

use crate::paths::{Paths, write_private_atomic};
use crate::shortcut::Shortcut;

/// The one line the owner adds at the end of `~/.config/hypr/hyprland.lua`.
pub const HYPRLAND_LOAD_LINE: &str =
    "dofile(os.getenv(\"HOME\") .. \"/.warp/scribe/hyprland/warp-scribe.lua\")";

/// The seeded snippet, byte-for-byte the file the T05 Lua stub tests exercise.
pub const SNIPPET_SEED: &str = include_str!("../../../examples/hyprland/warp-scribe.lua");

/// The fallback lines in the seed that generation replaces with the installed
/// console-client path. Keeping the `WARP_SCRIBE_CLI` override preserves the
/// manual gate path.
const SEED_FALLBACK: &str =
    "    cli = (os.getenv(\"HOME\") or \"\") .. \"/.local/bin/warp-scribe-cli\"";

/// The seed's generated-shortcut marker. The default empty value keeps the
/// existing layout-aware Right Alt path; a custom shortcut writes its
/// Hyprland key string here.
const SEED_SHORTCUT: &str = "local custom_shortcut = \"\" -- WARP_SCRIBE_SHORTCUT";

/// What [`write`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The generated file was created or updated.
    Written,
    /// The file already held exactly the generated text.
    Unchanged,
}

#[derive(Debug, Error)]
pub enum SnippetError {
    #[error("cannot write the generated Hyprland snippet: {0}")]
    Io(#[from] io::Error),
}

/// Quote a value as a basic Lua string literal.
fn lua_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Render the snippet with `cli_path` as the installed console client. The
/// path is expected to be the installed absolute path; it is Lua-quoted.
pub fn render(cli_path: &Path) -> String {
    render_with_shortcut(cli_path, &Shortcut::right_alt())
}

/// Render the snippet for a selected shortcut. `right-alt` produces exactly
/// the existing layout-aware Right Alt/AltGr snippet; any other shortcut
/// replaces the generated marker with its consuming Hyprland hold bind.
pub fn render_with_shortcut(cli_path: &Path, shortcut: &Shortcut) -> String {
    render_str(cli_path.to_string_lossy().as_ref(), shortcut)
}

fn render_str(cli_path: &str, shortcut: &Shortcut) -> String {
    if !SNIPPET_SEED.contains(SEED_FALLBACK) {
        // Keeping this fallible would make `render` return a Result for a
        // build-time invariant; the test below proves it and the marker is in
        // the repository's own snippet. A naive caller still gets the seed
        // rather than a half-substituted file.
        return SNIPPET_SEED.to_string();
    }
    let fallback = format!("    cli = {}", lua_quote(cli_path));
    let generated = SNIPPET_SEED.replacen(SEED_FALLBACK, &fallback, 1);
    if shortcut.is_right_alt() || !generated.contains(SEED_SHORTCUT) {
        return generated;
    }
    let custom = format!(
        "local custom_shortcut = {} -- WARP_SCRIBE_SHORTCUT",
        lua_quote(&shortcut.hyprland_bind())
    );
    generated.replacen(SEED_SHORTCUT, &custom, 1)
}

/// Write the generated snippet into the app's own Hyprland directory
/// (`~/.warp/scribe/hyprland/warp-scribe.lua`), mode `0600`, atomically. Never
/// touches the owner's configuration. Returns [`WriteOutcome`] so onboarding
/// can report "generated" versus "already up to date".
pub fn write(paths: &Paths, cli_path: &Path) -> Result<WriteOutcome, SnippetError> {
    write_with_shortcut(paths, cli_path, &Shortcut::right_alt())
}

/// Like [`write`], but renders the owner's selected shortcut. Refuses to write
/// through a symlink and returns [`WriteOutcome::Unchanged`] when the exact
/// generated text is already there.
pub fn write_with_shortcut(
    paths: &Paths,
    cli_path: &Path,
    shortcut: &Shortcut,
) -> Result<WriteOutcome, SnippetError> {
    let target = paths.hyprland_snippet_file.as_path();
    let content = render_with_shortcut(cli_path, shortcut);
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(SnippetError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to write the generated snippet through a symlink",
            )));
        }
        Ok(_) => {
            if fs::read(target).ok().as_deref() == Some(content.as_bytes()) {
                return Ok(WriteOutcome::Unchanged);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(SnippetError::Io(error)),
    }
    write_private_atomic(target, content.as_bytes())?;
    Ok(WriteOutcome::Written)
}

/// The sibling console-client path when the GUI binary is installed beside
/// it (`bin/warp-scribe` -> `bin/warp-scribe-cli`). Falls back to the suite's
/// installed `~/.local/bin/warp-scribe-cli` when the current executable cannot
/// be resolved.
pub fn installed_cli_path() -> std::path::PathBuf {
    if let Ok(current) = std::env::current_exe()
        && let Some(sibling) = current.file_name().and_then(|name| {
            if name == "warp-scribe" || name == "warp-scribe.exe" {
                Some(current.with_file_name(if name == "warp-scribe.exe" {
                    "warp-scribe-cli.exe"
                } else {
                    "warp-scribe-cli"
                }))
            } else {
                None
            }
        })
    {
        return sibling;
    }
    let home = std::env::var_os("HOME").unwrap_or_default();
    std::path::PathBuf::from(home).join(".local/bin/warp-scribe-cli")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Env;

    #[test]
    fn generation_only_replaces_the_cli_fallback() {
        let cli = Path::new("/opt/warp suite/bin/warp-scribe-cli");
        let generated = render(cli);
        assert!(generated.contains("local cli = os.getenv(\"WARP_SCRIBE_CLI\")"));
        assert!(generated.contains("cli = \"/opt/warp suite/bin/warp-scribe-cli\""));
        assert!(!generated.contains(".. \"/.local/bin/warp-scribe-cli\""));
        assert!(
            SNIPPET_SEED.contains(SEED_FALLBACK),
            "the seed snippet must still carry the marker"
        );
        let restored = generated.replace(
            "    cli = \"/opt/warp suite/bin/warp-scribe-cli\"",
            SEED_FALLBACK,
        );
        assert_eq!(restored, SNIPPET_SEED);
    }

    #[test]
    fn a_selected_shortcut_replaces_the_generated_marker() {
        let cli = Path::new("/opt/warp-suite/bin/warp-scribe-cli");
        let shortcut = Shortcut::parse("ctrl+shift+space").unwrap();
        let generated = render_with_shortcut(cli, &shortcut);
        assert!(
            generated.contains(
                "local custom_shortcut = \"CTRL + SHIFT + Space\" -- WARP_SCRIBE_SHORTCUT"
            )
        );
        assert!(generated.contains("cli = \"/opt/warp-suite/bin/warp-scribe-cli\""));
        assert_eq!(
            render(cli),
            render_with_shortcut(cli, &Shortcut::right_alt())
        );
        assert!(SNIPPET_SEED.contains(SEED_SHORTCUT));
    }

    #[test]
    fn quotes_and_backslashes_are_lua_safe() {
        let generated = render(Path::new(r#"/tmp/a"b\c"#));
        assert!(generated.contains(r#"cli = "/tmp/a\"b\\c""#));
        assert!(!generated.contains('\u{0}'));
    }

    #[test]
    fn the_load_line_matches_the_tested_adr() {
        assert_eq!(
            HYPRLAND_LOAD_LINE,
            "dofile(os.getenv(\"HOME\") .. \"/.warp/scribe/hyprland/warp-scribe.lua\")"
        );
        assert!(SNIPPET_SEED.contains("no Hyprland IPC"));
        assert!(SNIPPET_SEED.contains("hl.unbind(\"ALT + Alt_R\")"));
        assert!(SNIPPET_SEED.contains("ISO_Level3_Shift"));
    }

    #[test]
    fn writes_privately_under_the_app_data_dir_and_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new([("HOME", home.path().to_str().unwrap())]);
        let paths = Paths::discover(&env).unwrap();
        let cli = Path::new("/home/u/.local/bin/warp-scribe-cli");
        assert_eq!(write(&paths, cli).unwrap(), WriteOutcome::Written);
        let path = &paths.hyprland_snippet_file;
        assert_eq!(fs::read_to_string(path).unwrap(), render(cli));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        assert_eq!(write(&paths, cli).unwrap(), WriteOutcome::Unchanged);
        assert!(
            !home.path().join(".config/hypr").exists(),
            "generation must never create or touch the owner's Hyprland config"
        );
    }
}
