//! First-run completion state for onboarding (T32).
//!
//! The settings schema does not carry onboarding history: whether the guided
//! first run has been finished is a small private marker file under
//! `~/.warp/scribe/onboarding.json`. A missing, unreadable, malformed or
//! newer-version marker means "not completed", so the app always has a safe
//! route back into setup; once completed, the app does not start the flow
//! again unless the owner explicitly reopens it. Dismissing or skipping a
//! step never marks the flow complete.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths::{Paths, write_private_atomic};

/// The marker version this build writes and reads.
pub const VERSION: u32 = 1;
const FILE_NAME: &str = "onboarding.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marker {
    version: u32,
    completed: bool,
}

impl Default for Marker {
    fn default() -> Self {
        Self {
            version: VERSION,
            completed: false,
        }
    }
}

/// The private marker file for this app data folder.
pub fn marker_path(paths: &Paths) -> PathBuf {
    paths.config_dir.join(FILE_NAME)
}

/// Whether the guided first run has been completed. Any missing, corrupt or
/// future-version marker is treated as incomplete: never crash at login and
/// never silently skip setup.
pub fn is_complete(paths: &Paths) -> bool {
    is_complete_at(&marker_path(paths))
}

/// Mark the guided first run complete atomically and privately. This never
/// records a key, transcript or any other user content.
pub fn mark_complete(paths: &Paths) -> io::Result<()> {
    mark_complete_at(&marker_path(paths))
}

/// Forget completion so the owner can be offered setup again (used by the
/// explicit "set up again" action and tests).
pub fn clear(paths: &Paths) -> io::Result<()> {
    clear_at(&marker_path(paths))
}

fn is_complete_at(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(marker) = serde_json::from_str::<Marker>(&text) else {
        return false;
    };
    marker.version == VERSION && marker.completed
}

fn mark_complete_at(path: &Path) -> io::Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && metadata.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to write the onboarding marker through a symlink",
        ));
    }
    let text = serde_json::to_vec(&Marker {
        version: VERSION,
        completed: true,
    })
    .map_err(io::Error::other)?;
    write_private_atomic(path, &text)
}

fn clear_at(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Env;

    fn scratch() -> (tempfile::TempDir, Paths) {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new([("HOME", home.path().to_str().unwrap())]);
        let paths = Paths::discover(&env).unwrap();
        (home, paths)
    }

    #[test]
    fn missing_malformed_and_future_markers_are_incomplete() {
        let (_home, paths) = scratch();
        assert!(!is_complete(&paths));
        let path = marker_path(&paths);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{not json").unwrap();
        assert!(!is_complete(&paths));
        fs::write(&path, r#"{"version":99,"completed":true}"#).unwrap();
        assert!(!is_complete(&paths));
        fs::write(&path, r#"{"version":1,"completed":false}"#).unwrap();
        assert!(!is_complete(&paths));
    }

    #[test]
    fn completion_is_private_idempotent_and_clearable() {
        let (_home, paths) = scratch();
        mark_complete(&paths).unwrap();
        assert!(is_complete(&paths));
        let path = marker_path(&paths);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        #[cfg(windows)]
        {
            assert!(
                crate::windows_support::has_owner_only_acl(&path, false),
                "onboarding marker ACL: {:?}",
                crate::windows_support::acl_sddl(&path)
            );
            assert!(
                crate::windows_support::has_owner_only_acl(path.parent().unwrap(), true),
                "config dir ACL: {:?}",
                crate::windows_support::acl_sddl(path.parent().unwrap())
            );
        }
        mark_complete(&paths).unwrap();
        assert!(is_complete(&paths));
        clear(&paths).unwrap();
        assert!(!is_complete(&paths));
        clear(&paths).unwrap();
        assert!(!is_complete(&paths));
    }

    #[test]
    fn refuses_a_symlink_marker() {
        let (home, paths) = scratch();
        let path = marker_path(&paths);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(home.path().join("elsewhere"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.path().join("elsewhere"), &path).unwrap();
        #[cfg(unix)]
        assert!(mark_complete(&paths).is_err());
    }
}
