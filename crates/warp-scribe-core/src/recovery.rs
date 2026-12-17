// SPDX-License-Identifier: MIT
//
// Portions of this module are derived from omarchy-scribe's recovery.rs (MIT,
// Copyright (c) 2026 Scribe contributors). The batch call goes through the
// provider seam and recovered text is recorded in Warp Scribe's history
// instead of the old app's transcript sidecar; the finished `<take>.txt` is an
// empty metadata-only on-disk idempotency marker. See LICENSE/NOTICE.
//! Failed-take recovery, retry-last and pruning (T26).
//!
//! A failed dictation keeps its finalised WAV in
//! `~/.warp/scribe/recordings/`. [`retry_last_with_backend`] turns the newest
//! retryable take back into text: it batch-transcribes through a
//! [`RetryBackend`], writes an empty private `<take>.txt` finished marker,
//! delivers the text at most once (paste once, clipboard fallback once), and
//! deletes the WAV on success. The marker never carries transcript text:
//! recoverable text lives in Warp Scribe's history (written once by the
//! controller with source `retry-last`). Nothing retries automatically: a
//! retry is another paid request and is always the user's choice (the failure
//! notification offers it).
//!
//! [`retry_last`] is the convenience adapter over the provider seam and a
//! [`PasteSink`]. `Session::retry_last` uses the connector/injector seams so
//! production wiring goes through the same idempotent core.
//!
//! Pruning applies the old limits (7 days / 200 MB), never deletes the newest
//! failed take (the retry copy) and never sees an in-progress spool because
//! only finalised WAVs are scanned.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use thiserror::Error;

use crate::audio::read_wav;
use crate::inject::PasteSink;
use crate::key::ApiKey;
use crate::paths::Paths;
use crate::provider::{BatchError, BatchOptions, BatchTranscript, TranscriptionProvider};
use crate::settings::Settings;

pub use crate::spool::{
    FailedTake, Recording, SpoolAction, TRANSCRIPT_EXTENSION, TakeOutcome, WAV_EXTENSION,
    is_retry_candidate, newest_failed_take, scan_recordings, spool_action, spool_finalised,
};

/// Recordings older than this are pruned.
pub const PRUNE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The recordings directory is pruned back to this size, oldest first.
pub const PRUNE_MAX_BYTES: u64 = 200 * 1024 * 1024;
/// The source marker written into history/usage for a recovered take.
pub const RETRY_SOURCE: &str = "retry-last";
/// Missing-key sentence used after a failed take when the local fallback is
/// not enabled.
const MISSING_KEY: &str = "no ElevenLabs API key; run `warp-scribe-cli config check`";

// ---------------------------------------------------------------------------
// retry-last
// ---------------------------------------------------------------------------

/// Inputs for one retry. The batch options mirror the live settings at retry
/// time; `recordings_dir` is the app's private spool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryOptions {
    pub recordings_dir: PathBuf,
    pub batch: BatchOptions,
}

impl RetryOptions {
    /// The app's recordings directory with default batch options.
    pub fn new(paths: &Paths) -> Self {
        Self {
            recordings_dir: paths.recordings_dir.clone(),
            batch: BatchOptions::default(),
        }
    }

    /// Build with the batch options from the current settings, including the
    /// retry-only local fallback flag.
    pub fn from_settings(settings: &Settings, paths: &Paths) -> Self {
        Self {
            recordings_dir: paths.recordings_dir.clone(),
            batch: BatchOptions::for_retry(settings),
        }
    }

    /// Build around an explicit directory (tests and diagnostics).
    pub fn in_dir(recordings_dir: impl Into<PathBuf>) -> Self {
        Self {
            recordings_dir: recordings_dir.into(),
            batch: BatchOptions::default(),
        }
    }
}

/// What `retry-last` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAction {
    /// There was no failed take to retry.
    NoTake,
    /// The insertion (paste/commit) succeeded.
    Pasted,
    /// Insertion failed, so the text was left on the clipboard instead.
    Copied,
    /// The take transcribed to nothing; it was retired without a paste.
    NoSpeech,
    /// The take is still on disk and can be retried again.
    Failed,
}

/// How one recovered text was delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Inserted directly (paste/token path).
    Pasted,
    /// Copied to the clipboard because direct insertion was unavailable.
    Copied,
}

/// The typed result rendered by the controller/CLI. The transcript is carried
/// only in `text` (for the controller to record intentionally); `Debug` and
/// `line` never print it.
#[derive(Clone, PartialEq, Eq)]
pub struct RetryResult {
    pub action: RetryAction,
    /// The transcript, for the controller/CLI. This module never prints it.
    pub text: String,
    /// The WAV that was selected, when there was one.
    pub take: Option<PathBuf>,
    /// The `<take>.txt` finished marker, when one was written. It is an empty
    /// metadata-only file (0600); the transcript text is only in `text` (for
    /// the controller to record in history), never on disk here.
    pub transcript: Option<PathBuf>,
    /// A failure or warning without the key or the transcript text.
    pub error: Option<String>,
    /// The batch model that produced the text, when transcription succeeded.
    pub model: Option<String>,
    /// Audio length of the selected WAV, when it was read.
    pub duration: Duration,
}

impl fmt::Debug for RetryResult {
    /// Redact the transcript: a stray `{:?}` in a log must not print it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RetryResult")
            .field("action", &self.action)
            .field("text_chars", &self.text.chars().count())
            .field("take", &self.take)
            .field("transcript", &self.transcript)
            .field("error", &self.error)
            .field("model", &self.model)
            .field("duration", &self.duration)
            .finish()
    }
}

impl RetryResult {
    /// The command failed; `NoTake` and `NoSpeech` are successful no-ops.
    pub fn failed(&self) -> bool {
        self.action == RetryAction::Failed
    }

    /// A quiet success when there is no failed take.
    pub fn no_take() -> Self {
        Self {
            action: RetryAction::NoTake,
            text: String::new(),
            take: None,
            transcript: None,
            error: None,
            model: None,
            duration: Duration::ZERO,
        }
    }

    /// One human-readable line for the controller/CLI. It names paths and
    /// counts but never contains the transcript itself.
    pub fn line(&self) -> String {
        let name = self
            .take
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "the recording".to_string());
        let transcript = self
            .transcript
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "nowhere".to_string());
        let line = match self.action {
            RetryAction::NoTake => "No failed recording to retry.".to_string(),
            RetryAction::NoSpeech => {
                format!("Retried {name}: no speech was detected; the take was removed.")
            }
            RetryAction::Pasted => format!(
                "Retried {name}: pasted {} characters; the text is recorded in history when \
                 history is enabled (finished marker {transcript}).",
                self.text.chars().count()
            ),
            RetryAction::Copied => format!(
                "Retried {name}: insertion was unavailable, so the text is on the clipboard and \
                 is recorded in history when history is enabled (finished marker {transcript})."
            ),
            RetryAction::Failed => format!(
                "Cannot retry {name}: {}",
                self.error.as_deref().unwrap_or("unknown error")
            ),
        };
        // A delivered transcript is still a success, but a WAV that could not
        // be deleted is retained private audio. Never silently report the
        // normal cleanup sentence when that happened.
        if self.action != RetryAction::Failed
            && let Some(warning) = &self.error
        {
            format!("{line} Warning: {warning}.")
        } else {
            line
        }
    }
}

/// The seam a retry needs: batch transcription and at-most-one delivery.
/// Production wraps the session's connector and injector; tests inject a
/// scripted backend so no network, clipboard or audio is touched.
#[allow(async_fn_in_trait)]
pub trait RetryBackend {
    async fn transcribe(
        &mut self,
        file_name: &str,
        wav: &[u8],
    ) -> Result<BatchTranscript, BatchError>;
    /// Deliver `text` at most once. Returning `Err` means direct insertion and
    /// clipboard fallback both failed; the text is already saved on disk and
    /// in history by the caller.
    async fn deliver(&mut self, text: &str) -> Result<Delivery, String>;
}

/// Provider + [`PasteSink`] adapter for [`retry_last`].
pub struct ProviderBackend<'a, P: PasteSink> {
    provider: &'a dyn TranscriptionProvider,
    key: Option<&'a ApiKey>,
    batch: &'a BatchOptions,
    paste: &'a P,
}

impl<P: PasteSink> RetryBackend for ProviderBackend<'_, P> {
    async fn transcribe(
        &mut self,
        file_name: &str,
        wav: &[u8],
    ) -> Result<BatchTranscript, BatchError> {
        // No key is only reported after a failed take exists, so a call with
        // an empty spool stays a quiet no-op and asks for no key. A local
        // engine or enabled retry fallback may transcribe without a cloud key;
        // otherwise the missing-key sentence is returned before the provider
        // is called.
        if self.batch.engine == crate::settings::Engine::ElevenLabs && !self.batch.local_fallback {
            let Some(key) = self.key else {
                return Err(BatchError::Connect(MISSING_KEY.to_string()));
            };
            return self
                .provider
                .transcribe_batch(file_name, wav, Some(key), self.batch)
                .await;
        }
        self.provider
            .transcribe_batch(file_name, wav, self.key, self.batch)
            .await
    }

    async fn deliver(&mut self, text: &str) -> Result<Delivery, String> {
        // At most one direct insertion and one clipboard fallback.
        match self.paste.paste(text).await {
            Ok(()) => Ok(Delivery::Pasted),
            Err(paste_error) => match self.paste.copy(text).await {
                Ok(()) => Ok(Delivery::Copied),
                Err(copy_error) => Err(format!("{paste_error}; clipboard fallback: {copy_error}")),
            },
        }
    }
}

/// Retry the newest failed take through the provider seam and a paste sink.
pub async fn retry_last<P: PasteSink>(
    options: &RetryOptions,
    provider: &dyn TranscriptionProvider,
    key: Option<&ApiKey>,
    paste: &P,
) -> RetryResult {
    let mut backend = ProviderBackend {
        provider,
        key,
        batch: &options.batch,
        paste,
    };
    retry_last_with_backend(options, &mut backend).await
}

/// Retry the newest failed take through an arbitrary [`RetryBackend`].
///
/// The order is deliberate: select a retryable finalised WAV, read it, batch
/// transcribe, write the private empty `<take>.txt` finished marker *before*
/// delivery, deliver at most once, then delete the WAV on success. The marker
/// holds no transcript text; the caller records `RetryResult::text` in history
/// exactly once. If delivery fails the WAV and marker stay, so a second call
/// cannot paste twice and the text remains recoverable in history. Empty
/// transcript deletes the take with no marker.
pub async fn retry_last_with_backend<B: RetryBackend>(
    options: &RetryOptions,
    backend: &mut B,
) -> RetryResult {
    let take = match newest_failed_take(&options.recordings_dir) {
        Ok(Some(take)) => take,
        Ok(None) => return RetryResult::no_take(),
        Err(error) => return failure(None, error.to_string(), None, Duration::ZERO),
    };

    let wav = match read_wav(&take.wav) {
        Ok(wav) => wav,
        Err(error) => {
            return failure(Some(take.wav), error.to_string(), None, Duration::ZERO);
        }
    };
    let duration = Duration::from_secs_f64(wav.audio.duration_s().max(0.0));
    let file_name = take
        .wav
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "take.wav".to_string());

    let transcript = match backend.transcribe(&file_name, &wav.bytes).await {
        Ok(transcript) => transcript,
        Err(error) => {
            return failure(Some(take.wav), error.to_string(), None, duration);
        }
    };

    let text = transcript.text;
    let model = Some(transcript.model);
    if text.trim().is_empty() {
        // An empty take is retired even if it is the newest failed take.
        if let Err(cleanup_error) = crate::spool::settle_path(&take.wav, TakeOutcome::Empty) {
            return RetryResult {
                action: RetryAction::Failed,
                text,
                take: Some(take.wav),
                transcript: None,
                error: Some(format!(
                    "no speech was detected, but the temporary recording could not be removed: \
                     {cleanup_error}; it remains a retry candidate and retained audio"
                )),
                model,
                duration,
            };
        }
        return RetryResult {
            action: RetryAction::NoSpeech,
            text,
            take: Some(take.wav),
            transcript: None,
            error: None,
            model,
            duration,
        };
    }

    // Write the empty finished marker first: it protects idempotence (a
    // second retry ignores this take) while holding no transcript text. The
    // controller records `text` in history, so a failed insertion stays
    // recoverable without storing the transcript in this file.
    if let Err(error) = write_marker(&take.transcript) {
        return failure(Some(take.wav), error.to_string(), model, duration);
    }

    let (action, mut error) = match backend.deliver(&text).await {
        Ok(Delivery::Pasted) => (RetryAction::Pasted, None),
        Ok(Delivery::Copied) => (RetryAction::Copied, None),
        Err(delivery_error) => (
            RetryAction::Failed,
            Some(format!(
                "cannot paste the transcript: {delivery_error}; the transcript is recorded in \
                 history when history is enabled"
            )),
        ),
    };

    if action != RetryAction::Failed
        && let Err(cleanup_error) =
            crate::spool::settle_path(&take.wav, TakeOutcome::RetriedSuccess)
    {
        // Delivery already succeeded and the empty marker makes the take
        // non-retryable. Keep that outcome, but report that private audio
        // could not be removed and is left for pruning/manual removal.
        error = Some(format!(
            "the transcript was delivered, but the temporary recording could not be removed: \
             {cleanup_error}; it is marked finished, will not be retried again, and remains \
             retained audio for pruning or manual removal"
        ));
    }

    RetryResult {
        action,
        text,
        take: Some(take.wav),
        transcript: Some(take.transcript),
        error,
        model,
        duration,
    }
}

fn failure(
    take: Option<PathBuf>,
    message: impl Into<String>,
    model: Option<String>,
    duration: Duration,
) -> RetryResult {
    RetryResult {
        action: RetryAction::Failed,
        text: String::new(),
        take,
        transcript: None,
        error: Some(message.into()),
        model,
        duration,
    }
}

/// True when a finalised failed take exists for `retry-last`.
pub fn retry_available(recordings_dir: &Path) -> bool {
    newest_failed_take(recordings_dir)
        .map(|take| take.is_some())
        .unwrap_or(false)
}

/// Write an empty, private (0600) `<take>.txt` finished marker atomically.
///
/// The file intentionally contains no transcript text: it is only the on-disk
/// idempotency marker so a second retry ignores the take. The transcript is
/// returned in [`RetryResult::text`] and recorded in history by the caller.
fn write_marker(path: &Path) -> Result<(), RecoveryError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    #[cfg(windows)]
    if !parent.as_os_str().is_empty() {
        crate::paths::ensure_private_dir(parent).map_err(|error| save_error(path, error))?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "take.txt".to_string());
    let pid = std::process::id();

    for attempt in 0..100 {
        let temporary = parent.join(format!(".{file_name}.tmp-{pid}-{attempt}"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = match options.open(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(save_error(path, error)),
        };
        #[cfg(windows)]
        if let Err(error) = crate::windows_support::apply_owner_only_acl(&temporary, false) {
            drop(file);
            let _ = fs::remove_file(&temporary);
            return Err(save_error(path, error));
        }
        let synced = file.sync_all();
        drop(file);
        if let Err(error) = synced {
            let _ = fs::remove_file(&temporary);
            return Err(save_error(path, error));
        }
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(&temporary);
            return Err(save_error(path, error));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        #[cfg(windows)]
        crate::windows_support::apply_owner_only_acl(path, false)
            .map_err(|error| save_error(path, error))?;
        return Ok(());
    }

    Err(save_error(
        path,
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot create a temporary file",
        ),
    ))
}

fn save_error(path: &Path, error: io::Error) -> RecoveryError {
    RecoveryError::Save {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Pruning
// ---------------------------------------------------------------------------

/// The age and size budget for the recordings directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneLimits {
    pub max_age: Duration,
    pub max_bytes: u64,
}

impl Default for PruneLimits {
    fn default() -> Self {
        Self {
            max_age: PRUNE_MAX_AGE,
            max_bytes: PRUNE_MAX_BYTES,
        }
    }
}

/// The files a prune removed and the space it recovered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub deleted: Vec<PathBuf>,
    pub bytes_freed: u64,
    pub kept: usize,
}

impl PruneReport {
    pub fn line(&self) -> String {
        format!(
            "pruned {} recordings ({} bytes); {} kept",
            self.deleted.len(),
            self.bytes_freed,
            self.kept
        )
    }
}

/// Pure prune planning: decide which finalised WAVs to delete without touching
/// disk. Everything older than `limits.max_age` goes first; if the remaining
/// files are over `limits.max_bytes`, the oldest go until the budget is met.
/// The newest failed take (the only WAV without a `.txt` finished marker) is never
/// selected, even when it is the oldest or the largest file.
pub fn plan_prune(recordings: &[Recording], now: SystemTime, limits: &PruneLimits) -> Vec<PathBuf> {
    let protected = recordings
        .iter()
        .filter(|recording| !recording.finished)
        .max_by(|left, right| {
            left.modified
                .cmp(&right.modified)
                .then_with(|| left.path.cmp(&right.path))
        })
        .map(|recording| recording.path.as_path());

    let mut ordered: Vec<&Recording> = recordings.iter().collect();
    ordered.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });

    let mut chosen: Vec<&Recording> = Vec::new();
    for recording in &ordered {
        if protected == Some(recording.path.as_path()) {
            continue;
        }
        if age(now, recording.modified) > limits.max_age {
            chosen.push(recording);
        }
    }

    let mut remaining_bytes: u64 = recordings
        .iter()
        .filter(|recording| !chosen.iter().any(|kept| kept.path == recording.path))
        .map(|recording| recording.size)
        .sum();

    for recording in &ordered {
        if remaining_bytes <= limits.max_bytes {
            break;
        }
        if protected == Some(recording.path.as_path())
            || chosen.iter().any(|kept| kept.path == recording.path)
        {
            continue;
        }
        chosen.push(recording);
        remaining_bytes = remaining_bytes.saturating_sub(recording.size);
    }

    chosen.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    chosen
        .into_iter()
        .map(|recording| recording.path.clone())
        .collect()
}

fn age(now: SystemTime, modified: SystemTime) -> Duration {
    now.duration_since(modified).unwrap_or_default()
}

/// Prune the recordings directory with the default 7-day / 200 MB budget.
pub fn prune_now(recordings_dir: &Path) -> Result<PruneReport, RecoveryError> {
    prune(recordings_dir, SystemTime::now(), &PruneLimits::default())
}

/// Apply [`plan_prune`] to `recordings_dir`.
///
/// Only finalised WAVs are considered, so an in-progress current take is never
/// touched; `.txt` finished markers are never deleted.
pub fn prune(
    recordings_dir: &Path,
    now: SystemTime,
    limits: &PruneLimits,
) -> Result<PruneReport, RecoveryError> {
    let recordings = scan_recordings(recordings_dir)
        .map_err(|error| RecoveryError::Directory(error.to_string()))?;
    let plan = plan_prune(&recordings, now, limits);
    let mut report = PruneReport {
        deleted: Vec::new(),
        bytes_freed: 0,
        kept: recordings.len(),
    };

    for path in plan {
        let size = recordings
            .iter()
            .find(|recording| recording.path == path)
            .map(|recording| recording.size)
            .unwrap_or(0);
        match fs::remove_file(&path) {
            Ok(()) => {
                report.deleted.push(path);
                report.bytes_freed += size;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(RecoveryError::Remove {
                    path: path.display().to_string(),
                    message: error.to_string(),
                });
            }
        }
    }
    report.kept = recordings.len().saturating_sub(report.deleted.len());
    Ok(report)
}

#[derive(Debug, Error)]
pub enum RecoveryError {
    #[error("cannot read the recordings directory: {0}")]
    Directory(String),
    #[error("cannot write the finished marker {path}: {message}")]
    Save { path: String, message: String },
    #[error("cannot remove {path}: {message}")]
    Remove { path: String, message: String },
}

/// Used by `Path::extension()` checks in tests and callers that only import
/// this module.
pub fn is_wav_name(path: &Path) -> bool {
    path.extension() == Some(OsStr::new(WAV_EXTENSION))
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::windows_support::{acl_sddl, has_owner_only_acl};

    #[test]
    fn the_retry_finished_marker_is_empty_and_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let recordings = dir.path().join("recordings");
        fs::create_dir_all(&recordings).unwrap();
        let marker = recordings.join("take-1.txt");
        write_marker(&marker).unwrap();
        assert_eq!(fs::metadata(&marker).unwrap().len(), 0);
        assert!(
            has_owner_only_acl(&marker, false),
            "marker ACL: {:?}",
            acl_sddl(&marker)
        );
        assert!(
            has_owner_only_acl(&recordings, true),
            "recordings dir ACL: {:?}",
            acl_sddl(&recordings)
        );
        let leftovers: Vec<_> = fs::read_dir(&recordings)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp markers left: {leftovers:?}");
    }
}
