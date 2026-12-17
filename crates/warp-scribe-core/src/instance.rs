//! One Warp Scribe core per user.
//!
//! The core owns the door endpoint, settings, history, session and spool, so
//! only one process may hold the data folder. The lock is an operating-system
//! file lock on `~/.warp/scribe/instance.lock`, held for the process's whole
//! life: the kernel releases it however the process ends, so an unclean exit
//! never leaves a lock a person has to remove. The lock file itself is left in
//! place as a recoverable diagnostic (pid + version); a stale file is simply
//! locked again by the next instance.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// The lock file's name inside the app data folder.
pub const LOCK_FILE: &str = "instance.lock";

/// This process's claim on the Warp Scribe data folder.
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl std::fmt::Debug for InstanceLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InstanceLock")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl InstanceLock {
    /// Claim the lock at the exact `instance.lock` path. Returns `Ok(None)`
    /// when another instance holds it; a missing parent is created privately.
    pub fn acquire(path: impl AsRef<Path>) -> io::Result<Option<Self>> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            crate::paths::ensure_private_dir(parent)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        // The lock file lives beside the key and IPC endpoint; give it the
        // same owner-only protected DACL as the other private files.
        #[cfg(windows)]
        if let Err(error) = crate::windows_support::apply_owner_only_acl(path, false) {
            drop(file);
            return Err(error);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        // The contents are for a person reading the folder; the lock is the
        // operating-system claim, not the file.
        file.set_len(0)?;
        writeln!(
            file,
            "pid {}\nversion {}",
            std::process::id(),
            env!("CARGO_PKG_VERSION")
        )?;
        let _ = file.sync_all();
        Ok(Some(Self {
            _file: file,
            path: path.to_path_buf(),
        }))
    }

    /// Claim `folder/instance.lock`.
    pub fn acquire_in(folder: &Path) -> io::Result<Option<Self>> {
        Self::acquire(folder.join(LOCK_FILE))
    }

    /// The path this instance holds, for diagnostics and probes.
    pub fn path(&self) -> &Path {
        &self.path
    }
}
