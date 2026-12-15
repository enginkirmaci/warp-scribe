//! Per-user Warp Scribe locations under `~/.warp/scribe` and `~/.warp/logs`.
//!
//! Warp Scribe owns its own tree: `~/.warp/scribe` for settings, the key,
//! history, the private recording spool, the media-pause ticket, the cues,
//! the door endpoint, the instance lock, the import report and the generated
//! Hyprland snippet, and the suite's shared `~/.warp/logs` for logs.
//!
//! The old `omarchy-scribe` tree (`~/.config/omarchy-scribe`,
//! `~/.local/share/omarchy-scribe`, `~/.local/state/omarchy-scribe` and the
//! legacy `~/.config/elevenlabs/api-key`) is modelled as *read-only* import
//! sources: nothing in this crate writes them. Ported from omarchy-scribe's
//! `paths.rs` (MIT; see NOTICE).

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

/// Read-only locations belonging to the old `omarchy-scribe` install.
#[derive(Debug, Clone)]
pub struct OldPaths {
    pub config_home: PathBuf,
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub key_file: PathBuf,
    pub legacy_key_file: PathBuf,
    pub data_dir: PathBuf,
    pub history_file: PathBuf,
    pub state_dir: PathBuf,
    pub recordings_dir: PathBuf,
    pub language_file: PathBuf,
}

/// The Warp Scribe locations plus the old import sources.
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
    pub media_pause_file: PathBuf,
    pub cues_dir: PathBuf,
    pub ipc_port_file: PathBuf,
    pub ipc_token_file: PathBuf,
    pub instance_lock_file: PathBuf,
    pub import_report_file: PathBuf,
    pub hyprland_dir: PathBuf,
    pub hyprland_snippet_file: PathBuf,
    /// The old tree, read-only, for the one-time importer and diagnostics.
    pub old: OldPaths,
}

impl Paths {
    /// Resolve the layout from `env`. Warp Scribe's own files always live
    /// under `$HOME/.warp`; the old tree honours its XDG overrides so the
    /// importer finds a real old install and tests can point at a fixture.
    pub fn discover(env: &Env) -> Result<Self, PathsError> {
        let home = env
            .non_empty("HOME")
            .map(PathBuf::from)
            .ok_or(PathsError::NoHome)?;

        // Warp Scribe's own tree: `~/.warp/scribe` and `~/.warp/logs`.
        let suite_root = home.join(".warp");
        let config_dir = suite_root.join("scribe");
        let logs_dir = suite_root.join("logs");

        // The old app's locations, used read-only by the importer.
        let old_config_home = env
            .non_empty("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let old_state_home = env
            .non_empty("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"));
        let old_data_home = env
            .non_empty("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let old_config_dir = old_config_home.join("omarchy-scribe");
        let old_state_dir = old_state_home.join("omarchy-scribe");
        let old_data_dir = old_data_home.join("omarchy-scribe");
        let language_file = env
            .non_empty("OMARCHY_LANGUAGE_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| old_config_home.join("omarchy/language"));

        let old = OldPaths {
            config_file: old_config_dir.join("config.toml"),
            key_file: old_config_dir.join("api-key"),
            legacy_key_file: old_config_home.join("elevenlabs/api-key"),
            history_file: old_data_dir.join("history.json"),
            recordings_dir: old_state_dir.join("recordings"),
            config_home: old_config_home,
            config_dir: old_config_dir,
            data_dir: old_data_dir,
            state_dir: old_state_dir,
            language_file,
        };

        Ok(Self {
            settings_file: config_dir.join("settings.json"),
            history_file: config_dir.join("history.json"),
            key_file: config_dir.join("api-key"),
            recordings_dir: config_dir.join("recordings"),
            media_pause_file: config_dir.join("media-pause.json"),
            cues_dir: config_dir.join("cues"),
            ipc_port_file: config_dir.join("ipc.port"),
            ipc_token_file: config_dir.join("ipc.token"),
            instance_lock_file: config_dir.join("instance.lock"),
            import_report_file: config_dir.join("import-omarchy-scribe.json"),
            hyprland_dir: config_dir.join("hyprland"),
            hyprland_snippet_file: config_dir.join("hyprland").join("warp-scribe.lua"),
            home,
            config_dir,
            logs_dir,
            old,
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
            options.open(path)?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Atomically replace `path` with `bytes`, mode `0600`, in a `0700` parent
/// directory.
///
/// The temporary file is created exclusively beside the target with `0600`,
/// flushed to disk, then renamed over the target; a crash leaves either the
/// old file or the complete new one. This is the write used for the API key
/// and the import report, and the mode pre-flight for the suite store.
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
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_overrides_are_used_for_the_old_tree_only() {
        let env = Env::new([
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/cfg"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_RUNTIME_DIR", "/run/u"),
        ]);
        let paths = Paths::discover(&env).unwrap();
        assert_eq!(paths.config_dir, PathBuf::from("/home/u/.warp/scribe"));
        assert_eq!(paths.logs_dir, PathBuf::from("/home/u/.warp/logs"));
        assert_eq!(
            paths.old.config_file,
            PathBuf::from("/cfg/omarchy-scribe/config.toml")
        );
        assert_eq!(
            paths.old.key_file,
            PathBuf::from("/cfg/omarchy-scribe/api-key")
        );
        assert_eq!(
            paths.old.legacy_key_file,
            PathBuf::from("/cfg/elevenlabs/api-key")
        );
        assert_eq!(paths.old.state_dir, PathBuf::from("/state/omarchy-scribe"));
        assert_eq!(
            paths.old.history_file,
            PathBuf::from("/data/omarchy-scribe/history.json")
        );
        assert_eq!(
            paths.old.language_file,
            PathBuf::from("/cfg/omarchy/language")
        );
        assert_eq!(
            paths.old.recordings_dir,
            PathBuf::from("/state/omarchy-scribe/recordings")
        );
    }

    #[test]
    fn home_fallback_is_used() {
        let env = Env::new([("HOME", "/home/u")]);
        let paths = Paths::discover(&env).unwrap();
        assert_eq!(
            paths.settings_file,
            PathBuf::from("/home/u/.warp/scribe/settings.json")
        );
        assert_eq!(
            paths.key_file,
            PathBuf::from("/home/u/.warp/scribe/api-key")
        );
        assert_eq!(
            paths.recordings_dir,
            PathBuf::from("/home/u/.warp/scribe/recordings")
        );
        assert_eq!(
            paths.ipc_port_file,
            PathBuf::from("/home/u/.warp/scribe/ipc.port")
        );
        assert_eq!(
            paths.import_report_file,
            PathBuf::from("/home/u/.warp/scribe/import-omarchy-scribe.json")
        );
        assert_eq!(
            paths.hyprland_snippet_file,
            PathBuf::from("/home/u/.warp/scribe/hyprland/warp-scribe.lua")
        );
        assert_eq!(paths.logs_dir, PathBuf::from("/home/u/.warp/logs"));
        assert_eq!(
            paths.old.config_file,
            PathBuf::from("/home/u/.config/omarchy-scribe/config.toml")
        );
        assert_eq!(
            paths.old.legacy_key_file,
            PathBuf::from("/home/u/.config/elevenlabs/api-key")
        );
        assert_eq!(
            paths.old.recordings_dir,
            PathBuf::from("/home/u/.local/state/omarchy-scribe/recordings")
        );
        assert_eq!(
            paths.old.history_file,
            PathBuf::from("/home/u/.local/share/omarchy-scribe/history.json")
        );
        assert_eq!(
            paths.old.language_file,
            PathBuf::from("/home/u/.config/omarchy/language")
        );
    }

    #[test]
    fn missing_home_is_an_error() {
        assert!(matches!(
            Paths::discover(&Env::default()),
            Err(PathsError::NoHome)
        ));
    }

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
}
