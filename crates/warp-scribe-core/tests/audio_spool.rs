//! T12: capture invariants behind the platform seam and the private WAV
//! spool, with fake sources and fake executables only. No microphone and no
//! real `pw-record` is ever started.

use std::collections::VecDeque;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use warp_scribe_core::audio::{
    AudioError, CHUNK_BYTES, PW_RECORD_ARGS, PwRecord, STOP_GRACE, pw_record_command,
};
use warp_scribe_core::audio::{
    CHANNELS, CHUNK_DURATION, CHUNK_SAMPLES, PRE_ROLL_CHUNKS, PreRoll, SAMPLE_RATE, ScriptedSource,
    SoundSource,
};
use warp_scribe_core::spool::{
    Spool, SpoolAction, TakeOutcome, is_retry_candidate, newest_failed_take, scan_recordings,
    settle_path, spool_action, spool_finalised,
};

#[cfg(unix)]
fn raw(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

#[cfg(unix)]
fn script(body: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("sh");
    command.args(["-c", body]);
    command
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

// ---------------------------------------------------------------------------
// Capture invariants
// ---------------------------------------------------------------------------

#[test]
#[cfg(unix)]
fn production_command_uses_the_exact_long_options() {
    let command = pw_record_command();
    let args: Vec<_> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        vec![
            "--rate",
            "16000",
            "--channels",
            "1",
            "--raw",
            "--format",
            "s16",
            "--latency",
            "20ms",
            "-"
        ]
    );
    assert_eq!(PW_RECORD_ARGS, args.as_slice());
    assert!(!args.iter().any(|arg| arg == "-r" || arg == "-c"));
    assert_eq!(SAMPLE_RATE, 16_000);
    assert_eq!(CHANNELS, 1);
    assert_eq!(CHUNK_SAMPLES, 1_600);
    assert_eq!(CHUNK_BYTES, 3_200);
    assert_eq!(CHUNK_DURATION, Duration::from_millis(100));
    assert_eq!(STOP_GRACE, Duration::from_millis(300));
}

#[tokio::test]
#[cfg(unix)]
async fn chunks_are_exactly_100_ms_and_the_last_is_short() {
    let dir = tempfile::tempdir().unwrap();
    let mut samples = vec![0i16; CHUNK_SAMPLES + 5];
    samples[..5].copy_from_slice(&[1, -2, 300, 400, 500]);
    let data_path = dir.path().join("raw");
    fs::write(&data_path, raw(&samples)).unwrap();
    let mut command = script("cat \"$SCRIBE_TEST_DATA\"");
    command.env("SCRIBE_TEST_DATA", &data_path);

    let mut source = PwRecord::from_command(command, None).unwrap();
    let first = source.next_chunk().await.unwrap().unwrap();
    assert_eq!(first.len(), CHUNK_SAMPLES);
    assert_eq!(&first[..5], &[1, -2, 300, 400, 500]);
    let last = source.next_chunk().await.unwrap().unwrap();
    assert_eq!(last.len(), 5);
    assert_eq!(source.next_chunk().await.unwrap(), None);
}

#[tokio::test]
#[cfg(unix)]
async fn a_fake_pw_record_executable_receives_the_command_and_audio_flows() {
    let dir = tempfile::tempdir().unwrap();
    let data_path = dir.path().join("raw");
    fs::write(&data_path, raw(&vec![9i16; CHUNK_SAMPLES])).unwrap();
    let args_log = dir.path().join("args.log");
    // Use an already-installed interpreter with the script as `-c` rather than
    // executing a file this process just wrote. Forking other test commands
    // while a write fd to that file is briefly open can make exec return
    // ETXTBSY ("Text file busy") on a busy CI runner.
    let mut command =
        script("printf '%s\\n' \"$@\" > \"$SCRIBE_ARGS_LOG\"\ncat \"$SCRIBE_TEST_DATA\"\n");
    command.arg("pw-record");
    command.args(PW_RECORD_ARGS);
    command.env("SCRIBE_ARGS_LOG", &args_log);
    command.env("SCRIBE_TEST_DATA", &data_path);
    let mut source = PwRecord::from_command(command, None).unwrap();
    let chunk = source.next_chunk().await.unwrap().unwrap();
    assert_eq!(chunk, vec![9i16; CHUNK_SAMPLES]);
    assert_eq!(source.next_chunk().await.unwrap(), None);

    let logged: Vec<String> = fs::read_to_string(&args_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(logged, PW_RECORD_ARGS);
}

#[tokio::test]
#[cfg(unix)]
async fn an_early_exit_reports_the_last_stderr_line_and_never_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let command = script(
        "printf 'TRANSCRIPT_LEAK' ; printf 'first\\nno target node available\\n' >&2; exit 1",
    );
    let _ = dir;
    let mut source = PwRecord::from_command(command, None).unwrap();
    let error = source.next_chunk().await.unwrap_err();
    assert_eq!(
        error,
        AudioError::Exited("no target node available".to_string())
    );
    let text = error.to_string();
    assert!(text.contains("no target node available"));
    assert!(!text.contains("TRANSCRIPT_LEAK"));
}

#[tokio::test]
#[cfg(unix)]
async fn a_missing_program_is_a_typed_error() {
    let mut command = tokio::process::Command::new("/nonexistent/pw-record");
    command.arg("--rate");
    let error = match PwRecord::from_command(command, None) {
        Ok(_) => panic!("expected a missing program"),
        Err(error) => error,
    };
    assert_eq!(error, AudioError::Missing);
}

#[tokio::test]
#[cfg(unix)]
async fn max_session_ends_the_source_without_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let data_path = dir.path().join("raw");
    fs::write(&data_path, raw(&vec![0i16; CHUNK_SAMPLES])).unwrap();
    let mut command = script("sleep 0.1; cat \"$SCRIBE_TEST_DATA\"");
    command.env("SCRIBE_TEST_DATA", &data_path);

    let mut source = PwRecord::from_command(command, Some(Duration::from_millis(50))).unwrap();
    assert!(source.next_chunk().await.unwrap().is_some());
    assert_eq!(source.next_chunk().await.unwrap(), None);
}

#[tokio::test]
#[cfg(unix)]
async fn stop_is_bounded_even_when_the_child_ignores_sigint() {
    let command = script("trap '' INT; while true; do sleep 0.1; done");
    let mut source = PwRecord::from_command(command, None).unwrap();

    let started = Instant::now();
    source.stop().await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "stop took {:?}",
        started.elapsed()
    );
    assert_eq!(source.next_chunk().await.unwrap(), None);
}

#[tokio::test]
#[cfg(unix)]
async fn a_clean_source_end_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let data_path = dir.path().join("raw");
    fs::write(&data_path, raw(&vec![1i16; 10])).unwrap();
    let mut command = script("cat \"$SCRIBE_TEST_DATA\"");
    command.env("SCRIBE_TEST_DATA", &data_path);
    let mut source = PwRecord::from_command(command, None).unwrap();
    assert_eq!(source.next_chunk().await.unwrap().unwrap().len(), 10);
    assert_eq!(source.next_chunk().await.unwrap(), None);
}

#[tokio::test]
async fn scripted_source_ends_after_its_chunks_and_stops() {
    let mut source = ScriptedSource::new([vec![1i16; 4], vec![2i16; 2]]);
    assert_eq!(source.remaining(), 2);
    assert_eq!(source.next_chunk().await.unwrap().unwrap().len(), 4);
    assert_eq!(source.next_chunk().await.unwrap().unwrap().len(), 2);
    assert_eq!(source.next_chunk().await.unwrap(), None);
    source.stop().await;
    assert_eq!(source.next_chunk().await.unwrap(), None);
}

#[test]
fn pre_roll_buffer_keeps_the_newest_two_seconds_in_order() {
    let mut pre_roll = PreRoll::new();
    for index in 0..PRE_ROLL_CHUNKS + 3 {
        pre_roll.push(vec![index as i16; CHUNK_SAMPLES]);
    }
    assert_eq!(pre_roll.len(), PRE_ROLL_CHUNKS);
    assert_eq!(
        pre_roll.len() * CHUNK_SAMPLES,
        32_000,
        "two seconds at 16 kHz"
    );
    let chunks = pre_roll.into_chunks();
    assert_eq!(chunks.len(), PRE_ROLL_CHUNKS);
    assert_eq!(chunks[0][0], 3);
    assert_eq!(chunks[PRE_ROLL_CHUNKS - 1][0], (PRE_ROLL_CHUNKS + 2) as i16);
    let empty = PreRoll::with_capacity(0);
    assert!(empty.is_empty());
    assert_eq!(PreRoll::default().total_samples(), 0);
}

#[tokio::test]
async fn pre_roll_hooks_hold_the_last_two_seconds_behind_the_object_safe_seam() {
    let mut source: Box<dyn SoundSource> = Box::new(ScriptedSource::new(
        (0..PRE_ROLL_CHUNKS + 2).map(|index| vec![index as i16; 4]),
    ));
    let mut pre_roll: VecDeque<Vec<i16>> = VecDeque::new();
    while let Some(chunk) = source.next_chunk().await.unwrap() {
        pre_roll.push_back(chunk);
        if pre_roll.len() > PRE_ROLL_CHUNKS {
            pre_roll.pop_front();
        }
    }
    assert_eq!(pre_roll.len(), PRE_ROLL_CHUNKS);
    assert_eq!(pre_roll.front().unwrap()[0], 2);
    assert_eq!(
        PRE_ROLL_CHUNKS as u128 * CHUNK_DURATION.as_millis(),
        2_000,
        "the pre-roll window is two seconds of 100 ms chunks"
    );
}

// ---------------------------------------------------------------------------
// WAV spool
// ---------------------------------------------------------------------------

#[test]
fn wav_is_16khz_mono_16bit_and_private() {
    let dir = tempfile::tempdir().unwrap();
    let recordings = dir.path().join("recordings");
    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&[1, -2, 300]).unwrap();
    let path = spool.finish().unwrap();

    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(&bytes[12..16], b"fmt ");
    assert_eq!(u32_at(&bytes, 16), 16);
    assert_eq!(u16_at(&bytes, 20), 1);
    assert_eq!(u16_at(&bytes, 22), CHANNELS);
    assert_eq!(u32_at(&bytes, 24), SAMPLE_RATE);
    assert_eq!(u16_at(&bytes, 34), 16);
    assert_eq!(&bytes[36..40], b"data");
    assert_eq!(u32_at(&bytes, 40), 6);
    assert_eq!(bytes.len(), 44 + 6);

    let samples: Vec<i16> = bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect();
    assert_eq!(samples, vec![1, -2, 300]);

    #[cfg(unix)]
    {
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&recordings).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    #[cfg(windows)]
    {
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &path, false
        ));
        assert!(warp_scribe_core::windows_support::has_owner_only_acl(
            &recordings,
            true
        ));
    }
    assert!(spool_finalised(&path));
}

#[test]
fn an_unfinished_spool_is_recognisable_and_not_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let recordings = dir.path().join("recordings");
    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&[7, 8]).unwrap();
    let path = spool.path().to_path_buf();

    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        u32_at(&bytes, 40),
        0,
        "an in-progress spool has data size 0"
    );
    assert!(!spool_finalised(&path));
    assert!(
        !is_retry_candidate(&path),
        "an in-progress take is never retried"
    );
    assert!(scan_recordings(&recordings).unwrap().is_empty());

    let finished = spool.finish().unwrap();
    assert_eq!(finished, path);
    assert_eq!(u32_at(&fs::read(&path).unwrap(), 40), 4);
    assert!(is_retry_candidate(&path));
}

#[test]
fn dropping_an_unfinished_spool_still_patches_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let recordings = dir.path().join("recordings");
    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&[7, 8]).unwrap();
    let path = spool.path().to_path_buf();
    drop(spool);

    let bytes = fs::read(&path).unwrap();
    assert_eq!(u32_at(&bytes, 40), 4);
    assert_eq!(&bytes[44..], &[7, 0, 8, 0]);
    assert!(spool_finalised(&path));
}

#[test]
fn success_empty_and_retried_success_delete_the_wav_while_failure_keeps_it() {
    assert_eq!(spool_action(TakeOutcome::Success), SpoolAction::Delete);
    assert_eq!(spool_action(TakeOutcome::Empty), SpoolAction::Delete);
    assert_eq!(
        spool_action(TakeOutcome::RetriedSuccess),
        SpoolAction::Delete
    );
    assert_eq!(spool_action(TakeOutcome::Failure), SpoolAction::Keep);

    let dir = tempfile::tempdir().unwrap();
    let recordings = dir.path().join("recordings");

    for outcome in [
        TakeOutcome::Success,
        TakeOutcome::Empty,
        TakeOutcome::RetriedSuccess,
    ] {
        let mut spool = Spool::create(&recordings).unwrap();
        spool.write(&[1, 2]).unwrap();
        let path = spool.path().to_path_buf();
        let kept = spool.settle(outcome).unwrap();
        assert_eq!(kept, None, "{outcome:?} must delete its WAV");
        assert!(!path.exists(), "{outcome:?} left {}", path.display());
        assert!(
            !path.with_extension("txt").exists(),
            "no sidecar is retained"
        );
    }

    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&[3, 4]).unwrap();
    let path = spool.path().to_path_buf();
    let kept = spool.settle(TakeOutcome::Failure).unwrap();
    assert_eq!(kept.as_deref(), Some(path.as_path()));
    assert!(path.exists());
    assert!(spool_finalised(&path));
    assert!(is_retry_candidate(&path));
    assert!(!path.with_extension("txt").exists());
}

#[test]
fn settle_path_applies_the_matrix_to_an_existing_wav() {
    let dir = tempfile::tempdir().unwrap();
    let mut spool = Spool::create(dir.path()).unwrap();
    spool.write(&[1]).unwrap();
    let path = spool.finish().unwrap();
    assert_eq!(
        settle_path(&path, TakeOutcome::Failure).unwrap().as_deref(),
        Some(path.as_path())
    );
    assert!(path.exists());
    assert_eq!(settle_path(&path, TakeOutcome::Success).unwrap(), None);
    assert!(!path.exists());
    assert_eq!(settle_path(&path, TakeOutcome::Empty).unwrap(), None);
}

#[test]
fn symlinks_non_wavs_unfinished_and_finished_takes_are_not_retry_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let recordings = dir.path().join("recordings");

    let mut first = Spool::create(&recordings).unwrap();
    first.write(&[1, 2]).unwrap();
    let first_path = first.settle(TakeOutcome::Failure).unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(20));

    let mut second = Spool::create(&recordings).unwrap();
    second.write(&[3, 4]).unwrap();
    let second_path = second.settle(TakeOutcome::Failure).unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(20));

    // A newer finalised take with a transcript sidecar is finished and ignored.
    let mut finished = Spool::create(&recordings).unwrap();
    finished.write(&[5, 6]).unwrap();
    let finished_path = finished.settle(TakeOutcome::Failure).unwrap().unwrap();
    fs::write(finished_path.with_extension("txt"), "done\n").unwrap();
    std::thread::sleep(Duration::from_millis(20));

    // A symlink to a valid WAV is never a candidate.
    #[cfg(unix)]
    let link = {
        let link = recordings.join("take-link.wav");
        std::os::unix::fs::symlink(&first_path, &link).unwrap();
        link
    };
    // Non-WAV files and a bogus .wav with bad header are ignored.
    fs::write(recordings.join("notes.txt"), "not audio").unwrap();
    fs::write(recordings.join("bogus.wav"), "not a wave file").unwrap();
    // A live spool is in progress and not yet retryable.
    let mut live = Spool::create(&recordings).unwrap();
    live.write(&[7, 8]).unwrap();
    let live_path = live.path().to_path_buf();
    std::thread::sleep(Duration::from_millis(20));

    #[cfg(unix)]
    assert!(!is_retry_candidate(&link));
    assert!(!is_retry_candidate(&finished_path));
    assert!(!is_retry_candidate(&live_path));
    assert!(!is_retry_candidate(&recordings.join("notes.txt")));
    assert!(!is_retry_candidate(&recordings.join("bogus.wav")));
    assert!(is_retry_candidate(&first_path));
    assert!(is_retry_candidate(&second_path));

    let scanned = scan_recordings(&recordings).unwrap();
    let names: Vec<String> = scanned
        .iter()
        .map(|recording| {
            recording
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    #[cfg(unix)]
    assert!(
        !names.iter().any(|name| name == "take-link.wav"),
        "symlink scanned: {names:?}"
    );
    assert!(!names.contains(&"notes.txt".to_string()));
    assert!(!names.contains(&"bogus.wav".to_string()));
    assert!(
        !scanned.iter().any(|recording| recording.path == live_path),
        "in-progress take scanned"
    );
    let finished_row = scanned
        .iter()
        .find(|recording| recording.path == finished_path)
        .expect("finished finalised WAV is listed");
    assert!(finished_row.finished);

    let newest = newest_failed_take(&recordings).unwrap().unwrap();
    assert_eq!(newest.wav, second_path);
    assert_eq!(newest.transcript, second_path.with_extension("txt"));

    // Once closed, the live take becomes the newest failed take.
    drop(live);
    let newest = newest_failed_take(&recordings).unwrap().unwrap();
    assert_eq!(newest.wav, live_path);

    // A missing directory is simply empty.
    assert!(
        scan_recordings(&dir.path().join("missing"))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        newest_failed_take(&dir.path().join("missing")).unwrap(),
        None
    );
}
