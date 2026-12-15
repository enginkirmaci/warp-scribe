//! One Warp Scribe per user.
//!
//! The app's door endpoint and data files are single-writer. A second launch
//! normally forwards `open` to the live instance and exits; the lock is the
//! backstop for the window where the live process holds the data folder but
//! has not bound its door yet (or its door failed).
//!
//! The lock is an operating-system file lock held for the process's whole
//! life: the kernel releases it however the process ends, so a crash never
//! leaves a lock a person has to remove.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The lock file's name inside the folder it guards.
const LOCK_FILE: &str = "instance.lock";

/// This process's claim on the app's data folder.
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// Claim the app's data folder, or `None` when another instance holds it.
    pub fn acquire() -> std::io::Result<Option<Self>> {
        Self::acquire_in(&crate::paths::AppPaths::config_dir())
    }

    /// The probe seam: the same lock in an explicit folder.
    pub fn acquire_in(folder: &Path) -> std::io::Result<Option<Self>> {
        fs::create_dir_all(folder)?;
        let path = folder.join(LOCK_FILE);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error),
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
        Ok(Some(Self { _file: file, path }))
    }

    /// The path this instance holds, for diagnostics and probes.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_instance_is_refused_and_a_dropped_one_frees_the_lock() {
        let dir =
            std::env::temp_dir().join(format!("warpscribe-instance-probe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let first = InstanceLock::acquire_in(&dir)
            .expect("the folder is writable")
            .expect("the first instance takes the lock");
        assert!(
            InstanceLock::acquire_in(&dir)
                .expect("a second open does not fail")
                .is_none(),
            "a second instance is refused while the first holds the lock"
        );

        drop(first);
        assert!(
            InstanceLock::acquire_in(&dir)
                .expect("a third open does not fail")
                .is_some(),
            "the kernel releases the lock when the first instance ends"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
