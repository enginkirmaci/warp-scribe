//! Autostart registration for Warp Scribe.
//!
//! On Linux/XDG desktops the app writes one FreeDesktop entry under
//! `$XDG_CONFIG_HOME/autostart` (falling back to `$HOME/.config/autostart`)
//! when `start_at_login` is on and removes it when the setting is off. On
//! Windows the same setting is one per-user value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`; it needs no
//! administrator rights and never touches another application's value.
//!
//! Both platforms point at the running GUI executable with `--background`, so
//! a login launch starts the core and tray without opening the main window. A
//! second launch is taken by the running instance's door (see
//! `door::forward_ping`), so no duplicate core or login window appears.
//!
//! The module is headless and takes an [`Env`] snapshot on Linux so tests and
//! `doctor` never depend on the live process environment and never touch the
//! owner's real autostart directory unless they pass that environment
//! explicitly. The Windows registry backend implements [`AutostartStore`];
//! tests and diagnostics use `reconcile_with_store`/`status_with_store` with
//! an in-memory store so they can never touch the real registry.

use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
use std::fs;

use crate::paths::Env;

/// The entry's file name under the autostart directory.
pub const ENTRY_FILE: &str = "warp-scribe.desktop";

/// The per-user Run value name Warp Scribe owns on Windows.
#[cfg(windows)]
pub const RUN_VALUE_NAME: &str = "WarpScribe";
/// The `HKEY_CURRENT_USER` subkey holding per-user login programs.
#[cfg(windows)]
pub const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The GUI flag that starts the tray/core without opening the main window.
#[cfg(windows)]
pub const BACKGROUND_FLAG: &str = "--background";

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

/// What [`reconcile`] changed on autostart state.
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

/// A read-only summary of the user's autostart entry, for the app/doctor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartStatus {
    /// The entry path when a config root was named (or the HKCU value path on
    /// Windows).
    pub path: Option<PathBuf>,
    /// The entry file (or Run value) exists.
    pub installed: bool,
    /// The entry's `Exec` (or Run command) launches the background (login)
    /// mode.
    pub background: bool,
    /// The entry's `Exec` line (or Run command) as written, when readable.
    pub exec: Option<String>,
}

impl AutostartStatus {
    /// True when our entry exists and asks for `--background`.
    pub fn enabled(&self) -> bool {
        self.installed && self.background
    }
}

// ---------------------------------------------------------------------------
// Linux/XDG file backend
// ---------------------------------------------------------------------------

/// Apply the `start_at_login` setting: write the entry when `enable` is true
/// (idempotent when it already names this executable), remove our entry when
/// false. Never touches any other file in the autostart directory.
#[cfg(not(windows))]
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

/// Read the current autostart entry without changing anything.
#[cfg(not(windows))]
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

// ---------------------------------------------------------------------------
// Windows HKCU Run backend
// ---------------------------------------------------------------------------

/// The path label used for diagnostics and outcomes on Windows.
#[cfg(windows)]
fn registry_value_path() -> PathBuf {
    PathBuf::from(format!(r"HKCU\{RUN_KEY_PATH}\{RUN_VALUE_NAME}"))
}

/// Append one argument to a Windows command line, quoting it for
/// `CommandLineToArgvW`/`CreateProcessW`: the argument is always wrapped in
/// double quotes and backslashes before a quote (or before the closing quote)
/// are doubled so a path with spaces stays one argument.
#[cfg(windows)]
fn quote_windows_argument(argument: &str, output: &mut String) {
    output.push('"');
    let mut backslashes = 0usize;
    for ch in argument.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..=backslashes {
                    output.push('\\');
                }
                output.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    output.push('\\');
                }
                backslashes = 0;
                output.push(other);
            }
        }
    }
    for _ in 0..backslashes.saturating_mul(2) {
        output.push('\\');
    }
    output.push('"');
}

/// The exact HKCU Run command for `executable`: the quoted GUI path followed by
/// `--background`.
#[cfg(windows)]
pub fn windows_run_command(executable: &Path) -> String {
    let mut command = String::new();
    quote_windows_argument(&executable.to_string_lossy(), &mut command);
    command.push(' ');
    command.push_str(BACKGROUND_FLAG);
    command
}

/// True when a Run command asks for the background/tray login mode.
#[cfg(windows)]
fn command_line_requests_background(command: &str) -> bool {
    command
        .split_whitespace()
        .any(|part| part == BACKGROUND_FLAG)
}

/// The storage backend behind Windows autostart. Production uses the
/// current-user registry ([`AutostartStore`] is implemented for the Win32
/// backend below); tests and diagnostics inject an in-memory store through
/// [`reconcile_with_store`] and [`status_with_store`] so they never touch the
/// real registry or another application's Run value.
#[cfg(windows)]
pub trait AutostartStore {
    /// Human-readable location of Warp Scribe's own Run value.
    fn location(&self) -> PathBuf;
    /// Read only our Run value; `Ok(None)` when the key or value is absent.
    fn read(&self) -> io::Result<Option<String>>;
    /// Create or replace only our Run value.
    fn write(&self, command: &str) -> io::Result<()>;
    /// Remove only our Run value; `Ok(false)` when it was already absent.
    fn remove(&self) -> io::Result<bool>;
}

/// Apply `start_at_login` to an injected store: create/update only Warp
/// Scribe's own Run value when `enable` is true (idempotent when it already
/// names this executable), remove only that value when false.
#[cfg(windows)]
pub fn reconcile_with_store<S: AutostartStore + ?Sized>(
    enable: bool,
    executable: &Path,
    store: &S,
) -> io::Result<AutostartOutcome> {
    let location = store.location();
    if enable {
        let desired = windows_run_command(executable);
        let existing = store.read()?;
        match existing.as_deref() {
            Some(current) if current == desired => Ok(AutostartOutcome::Unchanged(location)),
            Some(_) => {
                store.write(&desired)?;
                Ok(AutostartOutcome::Updated(location))
            }
            None => {
                store.write(&desired)?;
                Ok(AutostartOutcome::Created(location))
            }
        }
    } else if store.remove()? {
        Ok(AutostartOutcome::Removed(location))
    } else {
        Ok(AutostartOutcome::AlreadyAbsent)
    }
}

/// Read the status of an injected store without changing it.
#[cfg(windows)]
pub fn status_with_store<S: AutostartStore + ?Sized>(store: &S) -> AutostartStatus {
    let location = store.location();
    match store.read() {
        Ok(Some(exec)) => {
            let background = command_line_requests_background(&exec);
            AutostartStatus {
                path: Some(location),
                installed: true,
                background,
                exec: Some(exec),
            }
        }
        Ok(None) | Err(_) => AutostartStatus {
            path: Some(location),
            installed: false,
            background: false,
            exec: None,
        },
    }
}

#[cfg(windows)]
fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn registry_error(context: &str, status: windows::Win32::Foundation::WIN32_ERROR) -> io::Error {
    io::Error::other(format!("{context}: {}", windows::core::Error::from(status)))
}

#[cfg(windows)]
struct RegistryKey(windows::Win32::System::Registry::HKEY);

#[cfg(windows)]
impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Registry::RegCloseKey(self.0);
        }
    }
}

/// Production current-user registry implementation for
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\WarpScribe`. It never
/// requests administrator rights and every operation is scoped to Warp
/// Scribe's own value name.
#[cfg(windows)]
struct RegistryRunValue;

#[cfg(windows)]
impl RegistryRunValue {
    fn for_current_user() -> Self {
        Self
    }
}

#[cfg(windows)]
impl AutostartStore for RegistryRunValue {
    fn location(&self) -> PathBuf {
        registry_value_path()
    }

    fn read(&self) -> io::Result<Option<String>> {
        use windows::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
        };
        use windows::Win32::System::Registry::{
            HKEY_CURRENT_USER, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegGetValueW,
        };
        use windows::core::PCWSTR;

        let subkey = wide_nul(RUN_KEY_PATH);
        let value = wide_nul(RUN_VALUE_NAME);
        let flags = RRF_RT_REG_SZ;
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes: u32 = 0;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(value.as_ptr()),
                flags,
                Some(&mut kind),
                None,
                Some(&mut bytes),
            )
        };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(registry_error("cannot read the per-user Run value", status));
        }
        if kind != REG_SZ {
            // A foreign value type under our name is reported as an existing
            // but unrecognised command so reconcile replaces it deliberately
            // and status never enables a broken login launch.
            return Ok(Some(String::new()));
        }
        // The size includes the terminating NUL for a string value; leave room
        // for it regardless and never trust the registry to have written one.
        let mut buffer = vec![0u16; (bytes as usize).div_ceil(2).saturating_add(1)];
        let mut data_bytes: u32 = (buffer.len() * 2)
            .try_into()
            .map_err(|_| io::Error::other("the Run value is too large to read"))?;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(value.as_ptr()),
                flags,
                Some(&mut kind),
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut data_bytes),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(registry_error("cannot read the per-user Run value", status));
        }
        let units = ((data_bytes as usize) / 2).min(buffer.len());
        let text = String::from_utf16_lossy(&buffer[..units]);
        Ok(Some(text.trim_end_matches('\0').to_string()))
    }

    fn write(&self, command: &str) -> io::Result<()> {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_CREATE_SUB_KEY, KEY_QUERY_VALUE, KEY_SET_VALUE,
            REG_OPTION_NON_VOLATILE, REG_SZ, RegCreateKeyExW, RegSetValueExW,
        };
        use windows::core::PCWSTR;

        let subkey = wide_nul(RUN_KEY_PATH);
        let mut raw = HKEY::default();
        let access = KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_CREATE_SUB_KEY;
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                None,
                &mut raw,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(registry_error(
                "cannot open or create the per-user Run key",
                status,
            ));
        }
        let key = RegistryKey(raw);
        let value = wide_nul(RUN_VALUE_NAME);
        let units: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        // REG_SZ bytes are UTF-16LE, including the terminating NUL.
        let data: &[u8] =
            unsafe { std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), units.len() * 2) };
        let status =
            unsafe { RegSetValueExW(key.0, PCWSTR(value.as_ptr()), None, REG_SZ, Some(data)) };
        if status != ERROR_SUCCESS {
            return Err(registry_error("cannot set the per-user Run value", status));
        }
        Ok(())
    }

    fn remove(&self) -> io::Result<bool> {
        use windows::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
        };
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, RegDeleteValueW, RegOpenKeyExW,
        };
        use windows::core::PCWSTR;

        let subkey = wide_nul(RUN_KEY_PATH);
        let mut raw = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut raw,
            )
        };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(false);
        }
        if status != ERROR_SUCCESS {
            return Err(registry_error("cannot open the per-user Run key", status));
        }
        let key = RegistryKey(raw);
        let value = wide_nul(RUN_VALUE_NAME);
        let status = unsafe { RegDeleteValueW(key.0, PCWSTR(value.as_ptr())) };
        if status == ERROR_SUCCESS {
            Ok(true)
        } else if status == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(registry_error(
                "cannot remove the per-user Run value",
                status,
            ))
        }
    }
}

/// Apply `start_at_login` to the current user's Run key. Kept signature
/// compatible with the XDG function; `env` does not choose the Windows
/// registry location. The value points at `executable` (quoted) with
/// `--background`.
#[cfg(windows)]
pub fn reconcile(enable: bool, executable: &Path, _env: &Env) -> io::Result<AutostartOutcome> {
    reconcile_with_store(enable, executable, &RegistryRunValue::for_current_user())
}

/// Read the current user's Run value without changing the registry. Read-only;
/// no key is created and no value is written or removed.
#[cfg(windows)]
pub fn status(_env: &Env) -> AutostartStatus {
    status_with_store(&RegistryRunValue::for_current_user())
}

#[cfg(all(test, not(windows)))]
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

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    /// In-memory registry stand-in holding Warp Scribe's own value plus an
    /// unrelated application's value that must never be modified.
    struct FakeRunValue {
        values: RefCell<BTreeMap<String, String>>,
        reads: Cell<usize>,
        writes: Cell<usize>,
        removes: Cell<usize>,
    }

    impl FakeRunValue {
        fn new() -> Self {
            let mut values = BTreeMap::new();
            values.insert(
                "SomeoneElse".to_string(),
                "\"C:\\Other App\\other.exe\" --startup".to_string(),
            );
            Self {
                values: RefCell::new(values),
                reads: Cell::new(0),
                writes: Cell::new(0),
                removes: Cell::new(0),
            }
        }

        fn with_value(value: Option<&str>) -> Self {
            let fake = Self::new();
            if let Some(value) = value {
                fake.values
                    .borrow_mut()
                    .insert(RUN_VALUE_NAME.to_string(), value.to_string());
            }
            fake
        }

        fn own_value(&self) -> Option<String> {
            self.values.borrow().get(RUN_VALUE_NAME).cloned()
        }

        fn other_value(&self) -> Option<String> {
            self.values.borrow().get("SomeoneElse").cloned()
        }
    }

    impl AutostartStore for FakeRunValue {
        fn location(&self) -> PathBuf {
            registry_value_path()
        }

        fn read(&self) -> io::Result<Option<String>> {
            self.reads.set(self.reads.get() + 1);
            Ok(self.own_value())
        }

        fn write(&self, command: &str) -> io::Result<()> {
            self.writes.set(self.writes.get() + 1);
            self.values
                .borrow_mut()
                .insert(RUN_VALUE_NAME.to_string(), command.to_string());
            Ok(())
        }

        fn remove(&self) -> io::Result<bool> {
            self.removes.set(self.removes.get() + 1);
            Ok(self.values.borrow_mut().remove(RUN_VALUE_NAME).is_some())
        }
    }

    #[test]
    fn the_run_command_quotes_the_gui_and_requests_background_mode() {
        let exe = Path::new(r"C:\Program Files\Warp Scribe\warp-scribe.exe");
        assert_eq!(
            windows_run_command(exe),
            "\"C:\\Program Files\\Warp Scribe\\warp-scribe.exe\" --background"
        );
        let plain = windows_run_command(Path::new(r"C:\warp-scribe.exe"));
        assert_eq!(plain, "\"C:\\warp-scribe.exe\" --background");
        // Trailing backslashes before the closing quote are doubled; embedded
        // quotes are escaped so they cannot break out of the argument.
        assert_eq!(
            windows_run_command(Path::new(r"C:\dir with space\")),
            "\"C:\\dir with space\\\\\" --background"
        );
        assert_eq!(
            windows_run_command(Path::new("C:\\odd\"name\\app.exe")),
            "\"C:\\odd\\\"name\\app.exe\" --background"
        );
    }

    #[test]
    fn background_detection_matches_only_the_flag_argument() {
        assert!(command_line_requests_background(
            r#""C:\Program Files\Warp Scribe\warp-scribe.exe" --background"#
        ));
        assert!(!command_line_requests_background(
            r#""C:\Program Files\Warp Scribe\warp-scribe.exe""#
        ));
        assert!(!command_line_requests_background(
            r#""C:\Program Files\--background\warp-scribe.exe""#
        ));
        assert!(!command_line_requests_background(
            r#""C:\Program Files\warp-scribe.exe" --background-other"#
        ));
        assert!(command_line_requests_background(
            r#""C:\warp-scribe.exe" --other --background"#
        ));
    }

    #[test]
    fn reconcile_creates_updates_is_idempotent_and_removes_only_our_value() {
        let fake = FakeRunValue::new();
        let location = registry_value_path();
        assert_eq!(location, registry_value_path());
        let first = Path::new(r"C:\Program Files\Warp Scribe\warp-scribe.exe");
        let second = Path::new(r"D:\Apps\Warp Scribe\warp-scribe.exe");

        assert_eq!(
            reconcile_with_store(true, first, &fake).unwrap(),
            AutostartOutcome::Created(location.clone())
        );
        assert_eq!(
            fake.own_value().as_deref(),
            Some("\"C:\\Program Files\\Warp Scribe\\warp-scribe.exe\" --background")
        );
        assert_eq!(fake.writes.get(), 1);
        let untouched = fake.other_value();
        assert_eq!(
            untouched.as_deref(),
            Some("\"C:\\Other App\\other.exe\" --startup")
        );

        // Saving again with the same executable is a no-op: no registry write.
        assert_eq!(
            reconcile_with_store(true, first, &fake).unwrap(),
            AutostartOutcome::Unchanged(location.clone())
        );
        assert_eq!(fake.writes.get(), 1);

        // Moving the installed GUI updates the same value in place.
        assert_eq!(
            reconcile_with_store(true, second, &fake).unwrap(),
            AutostartOutcome::Updated(location.clone())
        );
        assert_eq!(
            fake.own_value().as_deref(),
            Some("\"D:\\Apps\\Warp Scribe\\warp-scribe.exe\" --background")
        );
        assert_eq!(fake.writes.get(), 2);
        assert_eq!(fake.other_value(), untouched);

        // Disabling removes only Warp Scribe's value.
        assert_eq!(
            reconcile_with_store(false, second, &fake).unwrap(),
            AutostartOutcome::Removed(location.clone())
        );
        assert_eq!(fake.own_value(), None);
        assert_eq!(fake.other_value(), untouched);
        assert_eq!(fake.removes.get(), 1);
        assert_eq!(
            reconcile_with_store(false, second, &fake).unwrap(),
            AutostartOutcome::AlreadyAbsent
        );
        assert_eq!(fake.other_value(), untouched);
        assert_eq!(fake.removes.get(), 2);
    }

    #[test]
    fn status_is_read_only_and_reports_enabled_stale_and_disabled_values() {
        let empty = FakeRunValue::new();
        let disabled = status_with_store(&empty);
        assert_eq!(
            disabled.path.as_deref(),
            Some(registry_value_path().as_path())
        );
        assert!(!disabled.installed);
        assert!(!disabled.background);
        assert!(!disabled.enabled());
        assert!(disabled.exec.is_none());
        assert_eq!(empty.writes.get(), 0);
        assert_eq!(empty.removes.get(), 0);
        assert!(empty.reads.get() > 0);

        let command = "\"C:\\Program Files\\Warp Scribe\\warp-scribe.exe\" --background";
        let installed = FakeRunValue::with_value(Some(command));
        let enabled = status_with_store(&installed);
        assert!(enabled.installed);
        assert!(enabled.background);
        assert!(enabled.enabled());
        assert_eq!(enabled.exec.as_deref(), Some(command));
        assert_eq!(installed.writes.get(), 0);
        assert_eq!(installed.removes.get(), 0);
        assert_eq!(installed.own_value().as_deref(), Some(command));

        // A stale value pointing at the plain GUI is installed, not enabled,
        // and reading it still never writes or removes the registry value.
        let stale_command = "\"C:\\Program Files\\Warp Scribe\\warp-scribe.exe\"";
        let stale_store = FakeRunValue::with_value(Some(stale_command));
        let stale = status_with_store(&stale_store);
        assert!(stale.installed);
        assert!(!stale.background);
        assert!(!stale.enabled());
        assert_eq!(stale.exec.as_deref(), Some(stale_command));
        assert_eq!(stale_store.writes.get(), 0);
        assert_eq!(stale_store.removes.get(), 0);
        assert_eq!(stale_store.own_value().as_deref(), Some(stale_command));
    }
}
