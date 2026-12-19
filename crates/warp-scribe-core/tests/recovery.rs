//! T26 failed-take selection, retry-last, idempotence and pruning with a fake
//! provider and fake paste sink (no network, clipboard, audio or real key).

use std::collections::VecDeque;
use std::fs::{self, FileTimes, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use warp_scribe_core::inject::{InjectError, PasteSink};
use warp_scribe_core::key::ApiKey;
use warp_scribe_core::paths::Paths;
use warp_scribe_core::provider::{
    BatchError, BatchOptions, BatchTranscript, LiveOptions, ProviderError, ProviderFuture,
    TranscriptionProvider, VerifiedKey,
};
use warp_scribe_core::recovery::{
    PRUNE_MAX_AGE, PRUNE_MAX_BYTES, PruneLimits, Recording, RetryAction, RetryOptions,
    is_retry_candidate, newest_failed_take, plan_prune, prune, prune_now, retry_available,
    retry_last,
};
use warp_scribe_core::spool::{Spool, TRANSCRIPT_EXTENSION};

const KEY: &str = "test-key";
const SENTINEL: &str = "SECRET_TRANSCRIPT_SENTINEL";

struct FakeProvider {
    responses: Mutex<VecDeque<Result<BatchTranscript, BatchError>>>,
    calls: Mutex<Vec<(String, Vec<u8>, BatchOptions)>>,
}

impl FakeProvider {
    fn new(responses: Vec<Result<BatchTranscript, BatchError>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn text(text: &str) -> Self {
        Self::new(vec![Ok(BatchTranscript {
            text: text.to_string(),
            model: "scribe_v3".to_string(),
        })])
    }

    fn calls(&self) -> Vec<(String, Vec<u8>, BatchOptions)> {
        self.calls.lock().unwrap().clone()
    }
}

impl TranscriptionProvider for FakeProvider {
    fn connect_live<'a>(
        &'a self,
        _options: &'a LiveOptions,
        _key: Option<&'a ApiKey>,
        _previous_text: Option<String>,
    ) -> ProviderFuture<'a, Result<Box<dyn warp_scribe_core::provider::LiveSession>, ProviderError>>
    {
        Box::pin(async move { Err(ProviderError::Connect("unused".to_string())) })
    }

    fn transcribe_batch<'a>(
        &'a self,
        file_name: &'a str,
        wav: &'a [u8],
        _key: Option<&'a ApiKey>,
        options: &'a BatchOptions,
    ) -> ProviderFuture<'a, Result<BatchTranscript, BatchError>> {
        let file_name = file_name.to_string();
        let wav = wav.to_vec();
        let options = options.clone();
        Box::pin(async move {
            self.calls.lock().unwrap().push((file_name, wav, options));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(BatchError::BadResponse))
        })
    }

    fn verify_key<'a>(
        &'a self,
        _options: &'a LiveOptions,
        _key: Option<&'a ApiKey>,
    ) -> ProviderFuture<'a, Result<VerifiedKey, ProviderError>> {
        Box::pin(async move { Err(ProviderError::Connect("unused".to_string())) })
    }
}

#[derive(Clone)]
struct FakePaste {
    calls: Arc<Mutex<Vec<String>>>,
    paste_ok: bool,
    copy_ok: bool,
}

impl FakePaste {
    fn ok() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            paste_ok: true,
            copy_ok: true,
        }
    }

    fn paste_fails(copy_ok: bool) -> Self {
        Self {
            paste_ok: false,
            copy_ok,
            ..Self::ok()
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl PasteSink for FakePaste {
    async fn paste(&self, text: &str) -> Result<(), InjectError> {
        self.calls.lock().unwrap().push(format!("paste:{text}"));
        if self.paste_ok {
            Ok(())
        } else {
            Err(InjectError::Paste("guarded paste is disabled".to_string()))
        }
    }

    async fn copy(&self, text: &str) -> Result<(), InjectError> {
        self.calls.lock().unwrap().push(format!("copy:{text}"));
        if self.copy_ok {
            Ok(())
        } else {
            Err(InjectError::Clipboard("wl-copy failed".to_string()))
        }
    }
}

fn setup() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let paths = Paths::for_home(&home);
    (dir, paths)
}

fn key() -> ApiKey {
    ApiKey::new(KEY).unwrap()
}

fn speech() -> Vec<i16> {
    (0..1_600)
        .map(|index| ((index % 64) as i16 - 32) * 100)
        .collect()
}

fn make_take(dir: &Path, samples: &[i16], modified: SystemTime) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let mut spool = Spool::create(dir).unwrap();
    spool.write(samples).unwrap();
    let path = spool.finish().unwrap();
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    path
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn options(paths: &Paths) -> RetryOptions {
    let mut options = RetryOptions::new(paths);
    options.batch = BatchOptions {
        language: Some("tr".to_string()),
        keyterms: vec!["Warp".to_string()],
        no_verbatim: true,
        numbers_format: Some("digits"),
        tag_audio_events: false,
        ..BatchOptions::default()
    };
    options
}

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[test]
fn newest_failed_take_ignores_finished_unfinalised_symlink_and_non_wav() {
    let (_dir, paths) = setup();
    let recordings = paths.recordings_dir;
    let now = SystemTime::now();
    let older = make_take(&recordings, &speech(), now - Duration::from_secs(7_200));
    let newer = make_take(&recordings, &speech(), now - Duration::from_secs(3_600));
    let finished = make_take(&recordings, &speech(), now);
    fs::write(
        finished.with_extension(TRANSCRIPT_EXTENSION),
        "already done\n",
    )
    .unwrap();
    let mut live = Spool::create(&recordings).unwrap();
    live.write(&speech()).unwrap();
    let live_path = live.path().to_path_buf();
    // Non-WAV and a symlink with a .wav name that is newer than the failed take.
    fs::write(recordings.join("notes.txt"), b"not audio").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&finished, recordings.join("link.wav")).unwrap();
    fs::write(recordings.join("bad.wav"), b"not a wav").unwrap();

    let take = newest_failed_take(&recordings).unwrap().unwrap();
    assert_eq!(take.wav, newer);
    assert_eq!(take.transcript, newer.with_extension(TRANSCRIPT_EXTENSION));
    assert!(older.exists());
    assert!(is_retry_candidate(&newer));
    assert!(!is_retry_candidate(&finished));
    assert!(!is_retry_candidate(&live_path));
    assert!(retry_available(&recordings));

    let live_path = live.finish().unwrap();
    let take = newest_failed_take(&recordings).unwrap().unwrap();
    assert_eq!(take.wav, live_path);
    drop(finished);
}

#[test]
fn no_failed_take_is_not_available() {
    let (_dir, paths) = setup();
    assert!(!retry_available(&paths.recordings_dir));
    assert!(newest_failed_take(&paths.recordings_dir).unwrap().is_none());
}

// ---------------------------------------------------------------------------
// retry-last
// ---------------------------------------------------------------------------

#[tokio::test]
async fn retry_success_batches_delivers_once_saves_marker_and_deletes_wav() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let wav_bytes = fs::read(&take).unwrap();
    let provider = FakeProvider::text("merhaba dünya");
    let paste = FakePaste::ok();
    let options = options(&paths);

    let result = retry_last(&options, &provider, Some(&key()), &paste).await;
    assert_eq!(result.action, RetryAction::Pasted);
    assert!(!result.failed());
    assert_eq!(result.text, "merhaba dünya");
    assert_eq!(result.model.as_deref(), Some("scribe_v3"));
    assert_eq!(result.take.as_deref(), Some(take.as_path()));
    let transcript = take.with_extension(TRANSCRIPT_EXTENSION);
    assert_eq!(result.transcript.as_deref(), Some(transcript.as_path()));
    assert_eq!(result.error, None);
    assert_eq!(
        fs::read(&transcript).unwrap(),
        b"",
        "the finished marker must be metadata-only (no transcript text)"
    );
    #[cfg(unix)]
    assert_eq!(mode(&transcript), 0o600);
    #[cfg(windows)]
    {
        assert!(
            warp_scribe_core::windows_support::has_owner_only_acl(&transcript, false),
            "marker ACL: {:?}",
            warp_scribe_core::windows_support::acl_sddl(&transcript)
        );
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &paths.recordings_dir,
            true
        ));
    }
    assert!(!take.exists(), "a retried success deletes the WAV");
    assert_eq!(paste.calls(), vec!["paste:merhaba dünya"]);
    assert!(!retry_available(&paths.recordings_dir));

    let line = result.line();
    assert!(line.contains("pasted 13 characters"), "{line}");
    assert!(line.contains("in history"), "{line}");
    assert!(line.contains(&transcript.display().to_string()), "{line}");
    assert!(!line.contains("transcript saved to"), "{line}");
    assert!(!line.contains("merhaba"), "{line}");
    assert!(!format!("{result:?}").contains("merhaba"));
    assert!(!format!("{result:?}").contains(KEY));

    let calls = provider.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, take.file_name().unwrap().to_string_lossy());
    assert_eq!(calls[0].1, wav_bytes, "the original WAV bytes are uploaded");
    assert_eq!(calls[0].2.language.as_deref(), Some("tr"));
    assert_eq!(calls[0].2.keyterms, vec!["Warp"]);
    assert!(calls[0].2.no_verbatim);
    assert_eq!(calls[0].2.numbers_format, Some("digits"));
}

#[tokio::test]
async fn retry_is_idempotent_and_a_second_call_is_quiet_no_take() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let provider = FakeProvider::text("bir kez");
    let paste = FakePaste::ok();
    let options = options(&paths);

    let first = retry_last(&options, &provider, Some(&key()), &paste).await;
    assert_eq!(first.action, RetryAction::Pasted);
    let second = retry_last(&options, &provider, Some(&key()), &paste).await;
    assert_eq!(second.action, RetryAction::NoTake);
    assert!(second.text.is_empty());
    assert!(second.transcript.is_none());
    assert!(second.error.is_none());
    assert!(!second.failed());
    assert_eq!(second.line(), "No failed recording to retry.");
    assert_eq!(paste.calls(), vec!["paste:bir kez"]);
    assert_eq!(provider.calls().len(), 1, "no second paid request");
    assert!(!take.exists());
}

#[tokio::test]
async fn no_failed_take_asks_for_no_key_and_never_calls_the_provider() {
    let (_dir, paths) = setup();
    let provider = FakeProvider::new(Vec::new());
    let paste = FakePaste::ok();
    let result = retry_last(&options(&paths), &provider, None, &paste).await;
    assert_eq!(result.action, RetryAction::NoTake);
    assert!(!result.failed());
    assert!(result.error.is_none());
    assert!(provider.calls().is_empty());
    assert!(paste.calls().is_empty());
}

#[tokio::test]
async fn missing_key_after_a_failed_take_keeps_the_wav_and_names_the_next_step() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let provider = FakeProvider::new(Vec::new());
    let paste = FakePaste::ok();
    let result = retry_last(&options(&paths), &provider, None, &paste).await;
    assert_eq!(result.action, RetryAction::Failed);
    let error = result.error.as_deref().unwrap();
    assert!(error.contains("no ElevenLabs API key"), "{error}");
    assert!(error.contains("warp-scribe-cli config check"), "{error}");
    assert!(!error.contains(KEY));
    assert!(take.exists());
    assert!(!take.with_extension(TRANSCRIPT_EXTENSION).exists());
    assert!(provider.calls().is_empty());
    assert!(paste.calls().is_empty());
}

#[tokio::test]
async fn provider_failures_keep_the_wav_and_never_echo_the_key_or_transcript() {
    for (kind, error, needle) in [
        ("auth", BatchError::Unauthorized, "rejected the API key"),
        ("quota", BatchError::QuotaExceeded, "quota is exhausted"),
        (
            "server",
            BatchError::ServerError { status: 500 },
            "server error (HTTP 500)",
        ),
        ("timeout", BatchError::Timeout, "timed out"),
        (
            "connect",
            BatchError::Connect("offline".to_string()),
            "cannot reach ElevenLabs",
        ),
    ] {
        let (_dir, paths) = setup();
        let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
        let provider = FakeProvider::new(vec![Err(error)]);
        let paste = FakePaste::ok();
        let result = retry_last(&options(&paths), &provider, Some(&key()), &paste).await;
        assert_eq!(result.action, RetryAction::Failed);
        assert!(result.text.is_empty());
        let message = result.error.as_deref().unwrap();
        assert!(message.contains(needle), "{message}");
        if matches!(kind, "timeout" | "connect") {
            assert!(
                message.contains("check your network connection and try again"),
                "retry errors must name the next step: {message}"
            );
        }
        assert!(!message.contains(KEY), "{message}");
        assert!(take.exists(), "a provider failure keeps the WAV");
        assert!(!take.with_extension(TRANSCRIPT_EXTENSION).exists());
        assert!(paste.calls().is_empty());
    }
}

#[tokio::test]
async fn empty_transcript_deletes_the_take_without_pasting_or_a_marker() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let provider = FakeProvider::text("   \n\t ");
    let paste = FakePaste::ok();
    let result = retry_last(&options(&paths), &provider, Some(&key()), &paste).await;
    assert_eq!(result.action, RetryAction::NoSpeech);
    assert!(!result.failed());
    assert!(result.text.trim().is_empty());
    assert!(result.transcript.is_none());
    assert!(paste.calls().is_empty());
    assert!(!take.exists(), "an empty take is retired");
    assert!(!take.with_extension(TRANSCRIPT_EXTENSION).exists());
}

#[cfg(windows)]
fn hold_delete_lock(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    // Share read/write so the retry can still read the WAV, but not DELETE so
    // the Windows filesystem refuses remove_file while this test handle lives.
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[tokio::test]
async fn a_locked_empty_take_is_reported_and_stays_retryable() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let delete_lock = hold_delete_lock(&take);
    let provider = FakeProvider::text("   ");
    let paste = FakePaste::ok();
    let result = retry_last(&options(&paths), &provider, Some(&key()), &paste).await;
    assert_eq!(result.action, RetryAction::Failed);
    assert!(result.failed());
    assert!(result.transcript.is_none());
    assert!(take.exists(), "the undeletable audio must not be hidden");
    assert!(retry_available(&paths.recordings_dir));
    let message = result.error.as_deref().unwrap();
    assert!(message.contains("could not be removed"), "{message}");
    assert!(result.line().contains("could not be removed"));
    assert!(paste.calls().is_empty());
    drop(delete_lock);
}

#[cfg(windows)]
#[tokio::test]
async fn delivered_text_with_undeletable_audio_warns_and_is_not_retried_again() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let delete_lock = hold_delete_lock(&take);
    let provider = FakeProvider::text("bir kez");
    let paste = FakePaste::ok();
    let result = retry_last(&options(&paths), &provider, Some(&key()), &paste).await;
    assert_eq!(result.action, RetryAction::Pasted);
    assert!(!result.failed(), "delivery itself succeeded");
    assert!(take.exists());
    assert!(take.with_extension(TRANSCRIPT_EXTENSION).exists());
    assert!(!retry_available(&paths.recordings_dir));
    let warning = result.error.as_deref().unwrap();
    assert!(warning.contains("could not be removed"), "{warning}");
    let line = result.line();
    assert!(line.contains("Warning:"), "{line}");
    assert!(line.contains("could not be removed"), "{line}");
    assert!(
        !line.contains("bir kez"),
        "the transcript is never in the note"
    );
    drop(delete_lock);
}

#[tokio::test]
async fn paste_failure_falls_back_to_one_clipboard_copy() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let provider = FakeProvider::text("pano metni");
    let paste = FakePaste::paste_fails(true);
    let result = retry_last(&options(&paths), &provider, Some(&key()), &paste).await;
    assert_eq!(result.action, RetryAction::Copied);
    assert!(!result.failed());
    assert_eq!(
        paste.calls(),
        vec![
            "paste:pano metni".to_string(),
            "copy:pano metni".to_string()
        ]
    );
    let transcript = take.with_extension(TRANSCRIPT_EXTENSION);
    assert_eq!(fs::read(&transcript).unwrap(), b"");
    assert!(!take.exists());
    let line = result.line();
    assert!(line.contains("clipboard"), "{line}");
    assert!(line.contains("in history"), "{line}");
    assert!(!line.contains("pano metni"), "{line}");
}

#[tokio::test]
async fn failed_insertion_keeps_wav_and_marker_and_never_pastes_twice() {
    let (_dir, paths) = setup();
    let take = make_take(&paths.recordings_dir, &speech(), SystemTime::now());
    let provider = FakeProvider::text(SENTINEL);
    let paste = FakePaste::paste_fails(false);
    let options = options(&paths);

    let result = retry_last(&options, &provider, Some(&key()), &paste).await;
    assert_eq!(result.action, RetryAction::Failed);
    assert_eq!(result.text, SENTINEL);
    let message = result.error.as_deref().unwrap();
    assert!(
        message.contains("the transcript is recorded in history when history is enabled"),
        "{message}"
    );
    assert!(!message.contains(SENTINEL), "{message}");
    assert!(!message.contains(KEY), "{message}");
    let transcript = take.with_extension(TRANSCRIPT_EXTENSION);
    assert_eq!(
        fs::read(&transcript).unwrap(),
        b"",
        "the marker must not store the transcript when insertion fails"
    );
    assert!(take.exists(), "both delivery paths failed, so keep the WAV");
    #[cfg(unix)]
    assert_eq!(mode(&transcript), 0o600);
    #[cfg(windows)]
    assert!(
        warp_scribe_core::windows_support::has_owner_only_acl(&transcript, false),
        "marker ACL: {:?}",
        warp_scribe_core::windows_support::acl_sddl(&transcript)
    );
    assert_eq!(
        paste.calls(),
        vec![format!("paste:{SENTINEL}"), format!("copy:{SENTINEL}")]
    );

    // The empty marker is the finished marker: a second retry cannot paste
    // twice or pay for another transcription; the controller records the text
    // in history once, which is where failed-insertion recovery lives.
    let second = retry_last(&options, &provider, Some(&key()), &paste).await;
    assert_eq!(second.action, RetryAction::NoTake);
    assert_eq!(provider.calls().len(), 1);
    assert_eq!(paste.calls().len(), 2);
}

// ---------------------------------------------------------------------------
// Pruning
// ---------------------------------------------------------------------------

fn recording(name: &str, size: u64, modified: SystemTime, finished: bool) -> Recording {
    Recording {
        path: PathBuf::from(name),
        size,
        modified,
        finished,
    }
}

fn same_paths(mut left: Vec<PathBuf>, mut right: Vec<PathBuf>) -> bool {
    left.sort();
    right.sort();
    left == right
}

#[test]
fn prune_defaults_are_seven_days_and_200_mb() {
    assert_eq!(PRUNE_MAX_AGE, Duration::from_secs(7 * 24 * 60 * 60));
    assert_eq!(PRUNE_MAX_BYTES, 200 * 1024 * 1024);
    assert_eq!(PruneLimits::default().max_age, PRUNE_MAX_AGE);
    assert_eq!(PruneLimits::default().max_bytes, PRUNE_MAX_BYTES);
}

#[test]
fn prune_plan_drops_expired_takes_but_never_the_newest_failed() {
    let now = SystemTime::now();
    let old_finished = recording(
        "old-finished.wav",
        1_000,
        now - Duration::from_secs(8 * 24 * 60 * 60),
        true,
    );
    let old_failed = recording(
        "old-failed.wav",
        1_000,
        now - Duration::from_secs(9 * 24 * 60 * 60),
        false,
    );
    let boundary = recording("exactly-7-days.wav", 1_000, now - PRUNE_MAX_AGE, true);
    let fresh = recording("fresh.wav", 1_000, now - Duration::from_secs(60), true);
    let entries = vec![
        old_finished.clone(),
        old_failed.clone(),
        boundary.clone(),
        fresh.clone(),
    ];
    let plan = plan_prune(&entries, now, &PruneLimits::default());
    assert!(same_paths(plan, vec![old_finished.path]));
    assert!(plan_prune(&[old_failed], now, &PruneLimits::default()).is_empty());
}

#[test]
fn prune_plan_removes_oldest_until_under_size_budget() {
    let now = SystemTime::now();
    let mb = 1024 * 1024;
    let limits = PruneLimits {
        max_age: Duration::from_secs(365 * 24 * 60 * 60),
        max_bytes: 200 * mb,
    };
    let entries: Vec<Recording> = (0..5)
        .map(|index| {
            recording(
                &format!("take-{index}.wav"),
                60 * mb,
                now - Duration::from_secs(60 * (5 - index)),
                index == 4,
            )
        })
        .collect();
    let plan = plan_prune(&entries, now, &limits);
    assert_eq!(
        plan,
        vec![PathBuf::from("take-0.wav"), PathBuf::from("take-1.wav")]
    );
}

#[test]
fn prune_plan_keeps_the_protected_take_even_when_huge() {
    let now = SystemTime::now();
    let protected = recording("protected.wav", 500 * 1024 * 1024, now, false);
    let other = recording("other.wav", 10, now - Duration::from_secs(1), true);
    let limits = PruneLimits {
        max_age: Duration::from_secs(365 * 24 * 60 * 60),
        max_bytes: 0,
    };
    let plan = plan_prune(&[protected, other.clone()], now, &limits);
    assert_eq!(plan, vec![other.path]);
}

#[test]
fn prune_deletes_expired_wavs_keeps_transcripts_newest_failed_and_current_spool() {
    let (_dir, paths) = setup();
    let recordings = paths.recordings_dir;
    let now = SystemTime::now();
    let old = make_take(
        &recordings,
        &speech(),
        now - Duration::from_secs(8 * 24 * 60 * 60),
    );
    let fresh = make_take(
        &recordings,
        &speech(),
        now - Duration::from_secs(24 * 60 * 60),
    );
    let newest_failed = make_take(&recordings, &speech(), now - Duration::from_secs(60));
    let transcript = old.with_extension(TRANSCRIPT_EXTENSION);
    fs::write(&transcript, "kept text\n").unwrap();

    // An unfinished current take with an artificially old mtime must never be
    // selected: scan_recordings only sees finalised WAVs.
    let mut live = Spool::create(&recordings).unwrap();
    live.write(&speech()).unwrap();
    let live_path = live.path().to_path_buf();
    let file = OpenOptions::new().write(true).open(&live_path).unwrap();
    file.set_times(FileTimes::new().set_modified(now - Duration::from_secs(30 * 24 * 60 * 60)))
        .unwrap();
    drop(file);

    let report = prune(&recordings, now, &PruneLimits::default()).unwrap();
    assert_eq!(report.deleted, vec![old.clone()]);
    assert!(report.bytes_freed > 0);
    assert_eq!(report.kept, 2);
    assert!(!old.exists());
    assert!(fresh.exists());
    assert!(newest_failed.exists());
    assert!(live_path.exists(), "the current unfinished spool survives");
    assert!(transcript.exists());
    assert_eq!(fs::read_to_string(&transcript).unwrap(), "kept text\n");
    assert!(report.line().contains("pruned 1 recordings"));
    let _ = live.finish().unwrap();
}

#[test]
fn prune_ignores_a_missing_directory_and_prune_now_is_safe() {
    let (_dir, paths) = setup();
    let report = prune_now(&paths.recordings_dir).unwrap();
    assert!(report.deleted.is_empty());
    assert_eq!(report.kept, 0);
    assert!(!paths.recordings_dir.exists());
}
