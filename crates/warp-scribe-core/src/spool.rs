//! Private WAV spool for a take, with failure retention and success cleanup.
//!
//! Every take is written to a private `0600` WAV inside a `0700` directory
//! while it is in progress, so a crash or a failed connection still leaves the
//! audio for `retry-last`. The 44-byte header is written with a zero data size
//! and patched on finish (or drop), so an in-progress file is recognisable and
//! is not a retry candidate. A successful or empty take deletes its WAV; a
//! failed take keeps it. No successful audio or sidecar is retained.
//!
//! The candidate scan ignores symlinks and non-WAV files and never follows a
//! link out of the recordings directory. Ported from omarchy-scribe's
//! `spool.rs` and `recovery.rs` scan logic (MIT; see NOTICE).

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

use crate::audio::{CHANNELS, SAMPLE_RATE};

/// The canonical WAV header length this spool writes.
pub const WAV_HEADER_BYTES: usize = 44;
/// The file extension a retry candidate must have.
pub const WAV_EXTENSION: &str = "wav";
/// The per-take finished marker (`<take>.txt`). Warp Scribe's retry flow writes
/// it as an empty metadata-only 0600 file (no transcript text); an old sidecar
/// containing text is still respected as a finished marker for compatibility.
pub const TRANSCRIPT_EXTENSION: &str = "txt";
const MAX_DATA_BYTES: u64 = u32::MAX as u64 - 36;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SpoolError {
    #[error("cannot create the recordings directory: {0}")]
    Directory(String),
    #[error("cannot create the spool file: {0}")]
    Create(String),
    #[error("cannot write the spool: {0}")]
    Write(String),
    #[error("the recording is too large for a WAV file")]
    TooLarge,
}

/// The way one take ended. The session controller applies the first three
/// rows for live takes; `retry-last` applies the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeOutcome {
    /// Transcription delivered text.
    Success,
    /// The session failed; the WAV is the only copy of the audio.
    Failure,
    /// The take finished without usable text.
    Empty,
    /// A failed take was transcribed and delivered by `retry-last`.
    RetriedSuccess,
}

/// What to do with the WAV after a take reaches a [`TakeOutcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpoolAction {
    Keep,
    Delete,
}

/// The spool lifecycle matrix. No successful audio is kept (the old
/// `keep_audio` setting is gone), an empty take is deleted and a failed take
/// is always kept for retry.
pub fn spool_action(outcome: TakeOutcome) -> SpoolAction {
    match outcome {
        TakeOutcome::Failure => SpoolAction::Keep,
        TakeOutcome::Empty | TakeOutcome::Success | TakeOutcome::RetriedSuccess => {
            SpoolAction::Delete
        }
    }
}

/// Apply the lifecycle matrix to an already-finished WAV path. Returns the
/// kept path (`Some`) or `None` after a delete. A missing file on delete is
/// fine; a real removal error is reported.
pub fn settle_path(path: &Path, outcome: TakeOutcome) -> Result<Option<PathBuf>, SpoolError> {
    match spool_action(outcome) {
        SpoolAction::Keep => Ok(Some(path.to_path_buf())),
        SpoolAction::Delete => match fs::remove_file(path) {
            Ok(()) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SpoolError::Write(error.to_string())),
        },
    }
}

/// The WAV spool for one take.
pub struct Spool {
    path: PathBuf,
    file: Option<File>,
    data_bytes: u64,
    finished: bool,
}

impl Spool {
    pub fn create(dir: &Path) -> Result<Self, SpoolError> {
        create_private_dir(dir)?;
        let path = unique_path(dir);
        let mut file = open_private(&path)?;
        file.write_all(&header(0))
            .map_err(|error| SpoolError::Create(error.to_string()))?;
        Ok(Self {
            path,
            file: Some(file),
            data_bytes: 0,
            finished: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&mut self, samples: &[i16]) -> Result<(), SpoolError> {
        let bytes = samples.len().checked_mul(2).ok_or(SpoolError::TooLarge)? as u64;
        if self.data_bytes + bytes > MAX_DATA_BYTES {
            return Err(SpoolError::TooLarge);
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| SpoolError::Write("spool already finished".to_string()))?;
        let mut encoded = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            encoded.extend_from_slice(&sample.to_le_bytes());
        }
        file.write_all(&encoded)
            .map_err(|error| SpoolError::Write(error.to_string()))?;
        self.data_bytes += bytes;
        Ok(())
    }

    /// Finalise the header and return the WAV path, keeping the file.
    pub fn finish(mut self) -> Result<PathBuf, SpoolError> {
        self.finalise()?;
        Ok(self.path.clone())
    }

    /// Write the final WAV header in place while keeping the spool handle, so
    /// a batch take can read the finished WAV before `settle` decides whether
    /// to keep or delete it. Later `settle` calls are a no-op for the header.
    pub fn finalise_header(&mut self) -> Result<(), SpoolError> {
        self.finalise()
    }

    /// Finalise the header and apply the take lifecycle: success and empty
    /// takes delete the WAV (`None`), a failure keeps it (`Some(path)`).
    pub fn settle(mut self, outcome: TakeOutcome) -> Result<Option<PathBuf>, SpoolError> {
        self.finalise()?;
        match spool_action(outcome) {
            SpoolAction::Keep => Ok(Some(self.path.clone())),
            SpoolAction::Delete => match fs::remove_file(&self.path) {
                Ok(()) => Ok(None),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(SpoolError::Write(error.to_string())),
            },
        }
    }

    fn finalise(&mut self) -> Result<(), SpoolError> {
        if self.finished {
            return Ok(());
        }
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        file.seek(SeekFrom::Start(0))
            .map_err(|error| SpoolError::Write(error.to_string()))?;
        file.write_all(&header(self.data_bytes))
            .map_err(|error| SpoolError::Write(error.to_string()))?;
        file.sync_all()
            .map_err(|error| SpoolError::Write(error.to_string()))?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = self.finalise();
    }
}

fn create_private_dir(dir: &Path) -> Result<(), SpoolError> {
    #[cfg(windows)]
    {
        crate::paths::ensure_private_dir(dir)
            .map_err(|error| SpoolError::Directory(error.to_string()))
    }
    #[cfg(not(windows))]
    {
        fs::create_dir_all(dir).map_err(|error| SpoolError::Directory(error.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|error| SpoolError::Directory(error.to_string()))?;
        }
        Ok(())
    }
}

fn open_private(path: &Path) -> Result<File, SpoolError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|error| SpoolError::Create(error.to_string()))?;
    #[cfg(windows)]
    if let Err(error) = crate::windows_support::apply_owner_only_acl(path, false) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(SpoolError::Create(error.to_string()));
    }
    Ok(file)
}

fn unique_path(dir: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    for attempt in 0..1000 {
        let name = if attempt == 0 {
            format!("take-{stamp}-{pid}.wav")
        } else {
            format!("take-{stamp}-{pid}-{attempt}.wav")
        };
        let path = dir.join(name);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("take-{stamp}-{pid}-overflow.wav"))
}

fn header(data_bytes: u64) -> Vec<u8> {
    let data_bytes = data_bytes.min(MAX_DATA_BYTES) as u32;
    let mut header = Vec::with_capacity(WAV_HEADER_BYTES);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&CHANNELS.to_le_bytes());
    header.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    let byte_rate = SAMPLE_RATE * u32::from(CHANNELS) * 2;
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&(CHANNELS * 2).to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    header
}

// ---------------------------------------------------------------------------
// Retry candidate scanning
// ---------------------------------------------------------------------------

/// One finalised WAV in the recordings directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
    /// A `<take>.txt` finished marker exists, so the take is finished.
    pub finished: bool,
}

impl Recording {
    /// The `<take>.txt` finished marker path for this take.
    pub fn transcript_path(&self) -> PathBuf {
        self.path.with_extension(TRANSCRIPT_EXTENSION)
    }
}

/// The newest finalised, unfinished take in `recordings_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedTake {
    pub wav: PathBuf,
    /// The `<take>.txt` finished marker path (empty metadata-only file when
    /// recovery writes it; named `transcript` for compatibility).
    pub transcript: PathBuf,
    pub modified: SystemTime,
}

/// Find the newest failed take in `recordings_dir`.
///
/// A finished take has a `<take>.txt` finished marker and is ignored. Only finalised
/// spools count: the WAV data size is 0 while a spool is still being written,
/// so a retry during a dictation cannot pick up (and then delete) the take
/// that is currently being recorded.
pub fn newest_failed_take(recordings_dir: &Path) -> Result<Option<FailedTake>, SpoolError> {
    let mut failed: Vec<Recording> = scan_recordings(recordings_dir)?
        .into_iter()
        .filter(|recording| !recording.finished)
        .collect();
    failed.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(failed.pop().map(|recording| FailedTake {
        transcript: recording.transcript_path(),
        wav: recording.path,
        modified: recording.modified,
    }))
}

/// List the finalised WAVs in `recordings_dir`, finished or not.
///
/// A missing directory is an empty list. Symlinks and non-WAV files are never
/// candidates, and a symlink is never followed out of the directory.
pub fn scan_recordings(recordings_dir: &Path) -> Result<Vec<Recording>, SpoolError> {
    let entries = match fs::read_dir(recordings_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(SpoolError::Directory(format!(
                "{}: {error}",
                recordings_dir.display()
            )));
        }
    };

    let mut recordings = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| SpoolError::Directory(error.to_string()))?;
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        // Never follow a symlink out of the recordings directory.
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension() != Some(OsStr::new(WAV_EXTENSION)) {
            continue;
        }
        if !spool_finalised(&path) {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        let finished = path.with_extension(TRANSCRIPT_EXTENSION).exists();
        recordings.push(Recording {
            path,
            size: metadata.len(),
            modified,
            finished,
        });
    }
    Ok(recordings)
}

/// True when `path` itself (not a symlink) is a finalised, unfinished WAV that
/// can be retried: regular file, `.wav` extension, patched header with audio
/// and no `<take>.txt` finished marker.
pub fn is_retry_candidate(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    if path.extension() != Some(OsStr::new(WAV_EXTENSION)) {
        return false;
    }
    if !spool_finalised(path) {
        return false;
    }
    !path.with_extension(TRANSCRIPT_EXTENSION).exists()
}

/// True when the spool header says the take was finalised and has audio.
///
/// [`Spool`] writes a zero data size until it patches the header on finish
/// (or drop), so a recording in progress reads as not ready.
pub fn spool_finalised(path: &Path) -> bool {
    let mut header = [0u8; WAV_HEADER_BYTES];
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" || &header[36..40] != b"data" {
        return false;
    }
    let data_bytes = u32::from_le_bytes(header[40..44].try_into().unwrap_or([0; 4]));
    data_bytes > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_spool_has_zero_data_and_patches_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let mut spool = Spool::create(dir.path()).unwrap();
        spool.write(&[7, 8]).unwrap();
        let path = spool.path().to_path_buf();
        assert!(
            !spool_finalised(&path),
            "in-progress spool must not be retryable"
        );
        drop(spool);
        assert!(spool_finalised(&path));
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[44..], &[7, 0, 8, 0]);
    }

    #[cfg(windows)]
    #[test]
    fn the_spool_directory_and_wav_receive_owner_only_acls() {
        use crate::windows_support::{acl_sddl, has_owner_only_acl};
        let dir = tempfile::tempdir().unwrap();
        let recordings = dir.path().join("recordings");
        let mut spool = Spool::create(&recordings).unwrap();
        spool.write(&[1, 2]).unwrap();
        let path = spool.path().to_path_buf();
        assert!(
            has_owner_only_acl(&recordings, true),
            "spool dir ACL: {:?}",
            acl_sddl(&recordings)
        );
        assert!(
            has_owner_only_acl(&path, false),
            "spool file ACL: {:?}",
            acl_sddl(&path)
        );
        let finished = spool.finish().unwrap();
        assert_eq!(finished, path);
        assert!(has_owner_only_acl(&finished, false));
    }
}
