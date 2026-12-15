//! XDG autostart registration for Warp Scribe (T23).
//!
//! The app writes one FreeDesktop entry under `$XDG_CONFIG_HOME/autostart`
//! (falling back to `$HOME/.config/autostart`) when `start_at_login` is on and
//! removes it when the setting is off. The entry points at the running GUI
//! executable with `--background`, so a login launch starts the core and tray
//! without opening the main window. A second launch is taken by the running
//! instance's door (see `door::forward_ping`), so no duplicate core or login
//! window appears.
//!
//! The module is headless and takes an [`Env`] snapshot so tests and `doctor`
//! never depend on the live process environment and never touch the owner's
//! real autostart directory unless they pass that environment explicitly.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::paths::Env;

/// The entry's file name under the autostart directory.
pub const ENTRY_FILE: &str = "warp-scribe.desktop";

/// The autostart directory for `env`: `$XDG_CONFIG_HOME/autostart`, else
/// `$HOME/.config/autostart`. `None` when neither variable is set.
pub fn autostart_dir(env: &Env) -> Option<PathBuf> {
    let base = env
        .get("XDG_CONFIG_HOME")
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env.get("HOME")
                .filter(|value| !value.trim().is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("autostart"))
}

/// The full path of Warp Scribe's autostart entry, if the environment names a
/// config root.
pub fn entry_path(env: &Env) -> Option<PathBuf> {
    autostart_dir(env).map(|dir| dir.join(ENTRY_FILE))
}

/// Quote one program path for a desktop entry's `Exec` value.
///
/// The FreeDesktop spec reserves `"`, `` ` ``, `$` and `\` inside double
/// quotes; each is escaped with a backslash. A path with spaces stays one
/// argument instead of becoming program-plus-arguments.
pub fn exec_quoted(executable: &Path) -> String {
    let raw = executable.to_string_lossy();
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('"');
    for ch in raw.chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

/// The exact desktop-entry content for `executable`: the Warp Scribe identity
/// (the same `Icon` and `StartupWMClass` as the packaged desktop entry) plus
/// the `--background` login launch.
pub fn desktop_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Warp Scribe\n\
         Comment=Live dictation at the cursor with ElevenLabs Scribe\n\
         Exec={} --background\n\
         Icon=warpscribe\n\
         Terminal=false\n\
         Categories=Utility;\n\
         StartupWMClass=warp-scribe\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_quoted(executable)
    )
}

/// What [`reconcile`] changed on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartOutcome {
    Created(PathBuf),
    Updated(PathBuf),
    Unchanged(PathBuf),
    Removed(PathBuf),
    /// Disabling when no entry existed (or no config root was named).
    AlreadyAbsent,
}

impl AutostartOutcome {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Created(path)
            | Self::Updated(path)
            | Self::Unchanged(path)
            | Self::Removed(path) => Some(path),
            Self::AlreadyAbsent => None,
        }
    }
}

/// Apply the `start_at_login` setting: write the entry when `enable` is true
/// (idempotent when it already names this executable), remove our entry when
/// false. Never touches any other file in the autostart directory.
pub fn reconcile(enable: bool, executable: &Path, env: &Env) -> io::Result<AutostartOutcome> {
    let Some(path) = entry_path(env) else {
        if enable {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no HOME or XDG_CONFIG_HOME for the autostart directory",
            ));
        }
        return Ok(AutostartOutcome::AlreadyAbsent);
    };

    if enable {
        let contents = desktop_entry(executable);
        let existed = path.exists();
        if existed && fs::read_to_string(&path).is_ok_and(|current| current == contents) {
            return Ok(AutostartOutcome::Unchanged(path));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&path, contents)?;
        Ok(if existed {
            AutostartOutcome::Updated(path)
        } else {
            AutostartOutcome::Created(path)
        })
    } else if path.exists() {
        fs::remove_file(&path)?;
        Ok(AutostartOutcome::Removed(path))
    } else {
        Ok(AutostartOutcome::AlreadyAbsent)
    }
}

/// A read-only summary of the user's autostart entry, for the app/doctor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartStatus {
    /// The entry path when a config root was named.
    pub path: Option<PathBuf>,
    /// The entry file exists.
    pub installed: bool,
    /// The entry's `Exec` launches the background (login) mode.
    pub background: bool,
    /// The entry's `Exec` line as written, when readable.
    pub exec: Option<String>,
}

impl AutostartStatus {
    /// True when our entry exists and asks for `--background`.
    pub fn enabled(&self) -> bool {
        self.installed && self.background
    }
}

/// Read the current autostart entry without changing anything.
pub fn status(env: &Env) -> AutostartStatus {
    let path = entry_path(env);
    let Some(entry) = path.as_ref() else {
        return AutostartStatus {
            path: None,
            installed: false,
            background: false,
            exec: None,
        };
    };
    match fs::read_to_string(entry) {
        Ok(contents) => {
            let exec = contents
                .lines()
                .find_map(|line| line.strip_prefix("Exec="))
                .map(str::to_string);
            let background = exec
                .as_deref()
                .is_some_and(|value| value.split_whitespace().any(|part| part == "--background"));
            AutostartStatus {
                path,
                installed: true,
                background,
                exec,
            }
        }
        Err(_) => AutostartStatus {
            path,
            installed: false,
            background: false,
            exec: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_for(home: &Path) -> Env {
        Env::new([("HOME", home.to_string_lossy().into_owned())])
    }

    #[test]
    fn the_entry_path_prefers_xdg_config_home_and_falls_back_to_home() {
        let home = Path::new("/tmp/warp-scribe-home");
        let xdg = Path::new("/tmp/warp-scribe-xdg");
        let env = Env::new([
            ("HOME", home.to_string_lossy().into_owned()),
            ("XDG_CONFIG_HOME", xdg.to_string_lossy().into_owned()),
        ]);
        assert_eq!(
            entry_path(&env),
            Some(xdg.join("autostart").join(ENTRY_FILE))
        );
        assert_eq!(
            entry_path(&env_for(home)),
            Some(home.join(".config/autostart").join(ENTRY_FILE))
        );
        assert_eq!(entry_path(&Env::default()), None);
        // An empty override falls back to HOME, not an empty path.
        let empty_xdg = Env::new([
            ("HOME", home.to_string_lossy().into_owned()),
            ("XDG_CONFIG_HOME", String::new()),
        ]);
        assert_eq!(
            entry_path(&empty_xdg),
            Some(home.join(".config/autostart").join(ENTRY_FILE))
        );
    }

    #[test]
    fn exec_is_quoted_and_spec_escaped() {
        assert_eq!(
            exec_quoted(Path::new("/opt/Warp Scribe/warp-scribe")),
            "\"/opt/Warp Scribe/warp-scribe\""
        );
        assert_eq!(
            exec_quoted(Path::new("/tmp/a$b`c\"d\\e")),
            "\"/tmp/a\\$b\\`c\\\"d\\\\e\""
        );
    }

    #[test]
    fn the_entry_identifies_scribe_and_background_launch() {
        let entry = desktop_entry(Path::new("/home/u/.local/bin/warp-scribe"));
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("Type=Application\n"));
        assert!(entry.contains("Name=Warp Scribe\n"));
        assert!(entry.contains("Exec=\"/home/u/.local/bin/warp-scribe\" --background\n"));
        assert!(entry.contains("Icon=warpscribe\n"));
        assert!(entry.contains("StartupWMClass=warp-scribe\n"));
        assert!(entry.contains("Terminal=false\n"));
        assert!(!entry.contains("Hidden=true"));
    }

    #[test]
    fn reconcile_creates_updates_and_removes_only_our_entry() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let exe = Path::new("/opt/Warp Scribe/warp-scribe");
        let path = entry_path(&env).unwrap();

        assert_eq!(
            reconcile(true, exe, &env).unwrap(),
            AutostartOutcome::Created(path.clone())
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), desktop_entry(exe));
        assert_eq!(
            reconcile(true, exe, &env).unwrap(),
            AutostartOutcome::Unchanged(path.clone()),
            "a save that did not change the executable must not rewrite"
        );

        let other = Path::new("/tmp/other-warp-scribe");
        assert_eq!(
            reconcile(true, other, &env).unwrap(),
            AutostartOutcome::Updated(path.clone())
        );
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("other-warp-scribe")
        );

        // An unrelated autostart entry is left alone.
        let neighbor = path.parent().unwrap().join("someone-else.desktop");
        fs::write(&neighbor, "[Desktop Entry]\nName=Other\n").unwrap();
        assert_eq!(
            reconcile(false, other, &env).unwrap(),
            AutostartOutcome::Removed(path.clone())
        );
        assert!(!path.exists());
        assert!(neighbor.exists(), "only our entry is removed");
        assert_eq!(
            reconcile(false, other, &env).unwrap(),
            AutostartOutcome::AlreadyAbsent
        );
        assert!(neighbor.exists());
    }

    #[test]
    fn reconcile_reports_missing_home_without_writing() {
        let exe = Path::new("/bin/warp-scribe");
        let env = Env::default();
        let error = reconcile(true, exe, &env).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            reconcile(false, exe, &env).unwrap(),
            AutostartOutcome::AlreadyAbsent
        );
    }

    #[test]
    fn status_reads_the_entry_without_changing_it() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let exe = Path::new("/home/u/.local/bin/warp-scribe");
        let no_entry = status(&env);
        assert!(no_entry.path.is_some());
        assert!(!no_entry.installed);
        assert!(!no_entry.enabled());

        reconcile(true, exe, &env).unwrap();
        let entry = status(&env);
        assert!(entry.installed);
        assert!(entry.background);
        assert!(entry.enabled());
        assert_eq!(
            entry.exec.as_deref(),
            Some("\"/home/u/.local/bin/warp-scribe\" --background")
        );

        // A stale entry pointing at the plain GUI is installed but not the
        // background login launch.
        fs::write(
            entry_path(&env).unwrap(),
            "[Desktop Entry]\nType=Application\nExec=\"/bin/warp-scribe\"\n",
        )
        .unwrap();
        let stale = status(&env);
        assert!(stale.installed);
        assert!(!stale.background);
        assert!(!stale.enabled());
    }
}
