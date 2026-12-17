//! Per-user Warp Scribe locations under `~/.warp/scribe` and `~/.warp/logs`.
//!
//! Warp Scribe owns its own tree: `~/.warp/scribe` for settings, the key,
//! history, the private recording spool, the media-pause ticket, the cues,
//! the door endpoint, the instance lock and the generated Hyprland snippet,
//! and the suite's shared `~/.warp/logs` for logs. It never reads or resolves
//! the old app's directories. Ported from omarchy-scribe's `paths.rs` (MIT; see
//! NOTICE).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

/// The process environment, snapshotted so tests never read the real one.
#[derive(Debug, Clone, Default)]
pub struct Env {
    vars: BTreeMap<String, String>,
}

impl Env {
    pub fn from_process() -> Self {
        Self {
            vars: std::env::vars().collect(),
        }
    }

    pub fn new<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self {
            vars: pairs
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    fn non_empty(&self, key: &str) -> Option<&str> {
        self.get(key).filter(|value| !value.is_empty())
    }
}

#[derive(Debug, Error)]
pub enum PathsError {
    #[error("HOME is not set and no XDG directory override exists")]
    NoHome,
}

/// The Warp Scribe locations.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    /// `~/.warp/scribe`.
    pub config_dir: PathBuf,
    /// `~/.warp/logs` — the suite's shared log folder.
    pub logs_dir: PathBuf,
    pub settings_file: PathBuf,
    pub history_file: PathBuf,
    pub key_file: PathBuf,
    pub recordings_dir: PathBuf,
    /// `~/.warp/scribe/models` — the explicitly downloaded local Whisper model.
    pub models_dir: PathBuf,
    pub media_pause_file: PathBuf,
    pub cues_dir: PathBuf,
    pub ipc_port_file: PathBuf,
    pub ipc_token_file: PathBuf,
    pub instance_lock_file: PathBuf,
    pub hyprland_dir: PathBuf,
    pub hyprland_snippet_file: PathBuf,
}

impl Paths {
    /// Resolve the layout from `env`. Every file lives under `$HOME/.warp`;
    /// XDG overrides and the old app's tree are deliberately not consulted.
    pub fn discover(env: &Env) -> Result<Self, PathsError> {
        // Windows prefers USERPROFILE: a POSIX-style HOME leaked from a Git
        // Bash parent is not a valid Win32 path. Other platforms keep HOME
        // first and may still fall back to USERPROFILE when only that exists.
        let home_keys: [&str; 2] = if cfg!(windows) {
            ["USERPROFILE", "HOME"]
        } else {
            ["HOME", "USERPROFILE"]
        };
        let home = home_keys
            .into_iter()
            .find_map(|key| env.non_empty(key))
            .map(PathBuf::from)
            .ok_or(PathsError::NoHome)?;

        // Warp Scribe's own tree: `~/.warp/scribe` and `~/.warp/logs`.
        let suite_root = home.join(".warp");
        let config_dir = suite_root.join("scribe");
        let logs_dir = suite_root.join("logs");

        Ok(Self {
            settings_file: config_dir.join("settings.json"),
            history_file: config_dir.join("history.json"),
            key_file: config_dir.join("api-key"),
            recordings_dir: config_dir.join("recordings"),
            models_dir: config_dir.join("models"),
            media_pause_file: config_dir.join("media-pause.json"),
            cues_dir: config_dir.join("cues"),
            ipc_port_file: config_dir.join("ipc.port"),
            ipc_token_file: config_dir.join("ipc.token"),
            instance_lock_file: config_dir.join("instance.lock"),
            hyprland_dir: config_dir.join("hyprland"),
            hyprland_snippet_file: config_dir.join("hyprland").join("warp-scribe.lua"),
            home,
            config_dir,
            logs_dir,
        })
    }

    /// Resolve the layout from the process environment.
    pub fn from_process() -> Result<Self, PathsError> {
        Self::discover(&Env::from_process())
    }

    /// Resolve the layout against a scratch home, as tests do.
    pub fn for_home(home: impl AsRef<Path>) -> Self {
        Self::discover(&Env::new([(
            "HOME",
            home.as_ref().to_string_lossy().into_owned(),
        )]))
        .expect("a HOME path always resolves")
    }
}

// ---------------------------------------------------------------------------
// Private atomic writes
// ---------------------------------------------------------------------------

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Create `dir` (and parents) and make it private (`0700`).
pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    crate::windows_support::apply_owner_only_acl(dir, true)?;
    Ok(())
}

/// Make `path` exist as a private (`0600`) regular file without changing its
/// contents. Missing parents are created `0700`.
///
/// The suite store preserves an existing destination's mode across its atomic
/// rename; preparing the destination first means a first save cannot land
/// world-readable through the process umask.
pub(crate) fn prepare_private_file(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to write through a symlink",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            }
            #[cfg(windows)]
            crate::windows_support::apply_owner_only_acl(path, false)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let _file = options.open(path)?;
            #[cfg(windows)]
            crate::windows_support::apply_owner_only_acl(path, false)?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Tighten an existing regular file to the platform's private-file policy:
/// mode `0600` on Unix, an owner-only protected DACL on Windows.
pub(crate) fn tighten_private_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    crate::windows_support::apply_owner_only_acl(path, false)?;
    Ok(())
}

/// Atomically replace `path` with `bytes`, mode `0600`, in a `0700` parent
/// directory.
///
/// The temporary file is created exclusively beside the target with `0600`,
/// flushed to disk, then renamed over the target; a crash leaves either the
/// old file or the complete new one. This is the write used for the API key
/// and the mode pre-flight for the suite store.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::fs::OpenOptions;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("path has no parent directory"))?;
    ensure_private_dir(parent)?;

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".{file_name}.{nanos:x}-{}-{counter}.tmp",
        std::process::id()
    ));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    #[cfg(windows)]
    crate::windows_support::apply_owner_only_acl(&temp, false)?;
    let write_result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    crate::windows_support::apply_owner_only_acl(path, false)?;
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_overrides_do_not_move_warp_scribe_paths() {
        let home = Path::new("/home/u");
        let env = Env::new([
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/cfg"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_RUNTIME_DIR", "/run/u"),
        ]);
        let paths = Paths::discover(&env).unwrap();
        assert_eq!(paths.config_dir, home.join(".warp").join("scribe"));
        assert_eq!(paths.logs_dir, home.join(".warp").join("logs"));
        assert_eq!(
            paths.settings_file,
            home.join(".warp").join("scribe").join("settings.json")
        );
    }

    #[test]
    fn home_fallback_is_used() {
        let home = Path::new("/home/u");
        let env = Env::new([("HOME", "/home/u")]);
        let paths = Paths::discover(&env).unwrap();
        assert_eq!(
            paths.settings_file,
            home.join(".warp").join("scribe").join("settings.json")
        );
        assert_eq!(
            paths.key_file,
            home.join(".warp").join("scribe").join("api-key")
        );
        assert_eq!(
            paths.recordings_dir,
            home.join(".warp").join("scribe").join("recordings")
        );
        assert_eq!(
            paths.ipc_port_file,
            home.join(".warp").join("scribe").join("ipc.port")
        );
        assert_eq!(
            paths.hyprland_snippet_file,
            home.join(".warp")
                .join("scribe")
                .join("hyprland")
                .join("warp-scribe.lua")
        );
        assert_eq!(paths.logs_dir, home.join(".warp").join("logs"));
    }

    #[test]
    fn the_platform_home_variable_is_preferred_but_the_other_is_a_fallback() {
        let env = Env::new([("HOME", "/posix/home"), ("USERPROFILE", r"C:\Users\u")]);
        let paths = Paths::discover(&env).unwrap();
        let expected = if cfg!(windows) {
            PathBuf::from(r"C:\Users\u")
        } else {
            PathBuf::from("/posix/home")
        };
        assert_eq!(paths.home, expected);
        assert_eq!(
            paths.key_file,
            expected.join(".warp").join("scribe").join("api-key")
        );
        // An empty preferred variable falls back to the other one.
        let fallback = Env::new([("HOME", "/posix/home"), ("USERPROFILE", "")]);
        let paths = Paths::discover(&fallback).unwrap();
        assert_eq!(paths.home, PathBuf::from("/posix/home"));
    }

    #[test]
    fn missing_home_is_an_error() {
        assert!(matches!(
            Paths::discover(&Env::default()),
            Err(PathsError::NoHome)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn private_atomic_write_creates_private_parent_and_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/secret.txt");
        write_private_atomic(&path, b"first\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\n");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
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
        write_private_atomic(&path, b"second\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second\n");
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    }

    #[cfg(windows)]
    #[test]
    fn private_writes_and_tightening_use_owner_only_acls_on_windows() {
        use crate::windows_support::{has_owner_only_acl, set_acl_sddl_for_test};
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        let path = nested.join("secret.txt");
        write_private_atomic(&path, b"first\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\n");
        assert!(
            has_owner_only_acl(&nested, true),
            "directory ACL: {:?}",
            crate::windows_support::acl_sddl(&nested)
        );
        assert!(
            has_owner_only_acl(&path, false),
            "file ACL: {:?}",
            crate::windows_support::acl_sddl(&path)
        );
        write_private_atomic(&path, b"second\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second\n");
        assert!(has_owner_only_acl(&path, false));
        let leftovers: Vec<_> = fs::read_dir(&nested)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");

        // An existing directory is tightened in place.
        let existing = dir.path().join("existing");
        fs::create_dir(&existing).unwrap();
        assert!(!has_owner_only_acl(&existing, true));
        ensure_private_dir(&existing).unwrap();
        assert!(has_owner_only_acl(&existing, true));

        // A pre-existing permissive file is repaired without changing it.
        let loose = nested.join("loose.txt");
        fs::write(&loose, b"keep me").unwrap();
        set_acl_sddl_for_test(&loose, "D:P(A;;FA;;;WD)").unwrap();
        assert!(!has_owner_only_acl(&loose, false));
        prepare_private_file(&loose).unwrap();
        assert!(has_owner_only_acl(&loose, false));
        assert_eq!(fs::read(&loose).unwrap(), b"keep me");
        set_acl_sddl_for_test(&loose, "D:P(A;;FA;;;WD)").unwrap();
        tighten_private_file(&loose).unwrap();
        assert!(has_owner_only_acl(&loose, false));
        assert_eq!(fs::read(&loose).unwrap(), b"keep me");

        // Preparing a missing file creates an empty private placeholder.
        let placeholder = nested.join("placeholder.txt");
        prepare_private_file(&placeholder).unwrap();
        assert!(placeholder.exists());
        assert_eq!(fs::read(&placeholder).unwrap(), b"");
        assert!(has_owner_only_acl(&placeholder, false));
    }
}
