//! T28 generated cues and failure-tolerant playback with a fake playback seam.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::paths::Paths;
use warp_scribe_core::tones::{Cue, PlayFuture, Playback, ToneBank, TonePlayer};

#[derive(Clone, Default)]
struct FakePlayback {
    calls: Arc<Mutex<Vec<PathBuf>>>,
    fail: Arc<Mutex<Option<String>>>,
    delay: Duration,
}

impl FakePlayback {
    fn calls(&self) -> Vec<PathBuf> {
        self.calls.lock().unwrap().clone()
    }

    fn fail(&self, message: &str) {
        *self.fail.lock().unwrap() = Some(message.to_string());
    }
}

impl Playback for FakePlayback {
    fn play<'a>(&'a self, path: &'a Path) -> PlayFuture<'a> {
        let calls = self.calls.clone();
        let fail = self.fail.clone();
        let delay = self.delay;
        Box::pin(async move {
            calls.lock().unwrap().push(path.to_path_buf());
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if let Some(message) = fail.lock().unwrap().clone() {
                return Err(message);
            }
            Ok(())
        })
    }
}

fn home_paths(dir: &tempfile::TempDir) -> Paths {
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    Paths::for_home(home)
}

#[tokio::test]
async fn three_cues_are_generated_privately_and_cached() {
    let dir = tempfile::tempdir().unwrap();
    let paths = home_paths(&dir);
    let bank = ToneBank::new(&paths);
    assert_eq!(bank.dir(), paths.cues_dir.as_path());

    for cue in Cue::ALL {
        let path = bank.ensure(cue).unwrap();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), cue.file_name());
        #[cfg(unix)]
        {
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // Windows privacy is enforced with an owner-only protected DACL; it
        // is asserted by the `tones` unit test via `windows_support` and the
        // path tests, since `has_owner_only_acl` is crate-private.
        #[cfg(windows)]
        assert!(std::fs::metadata(&path).unwrap().is_file());
        assert!(!path.with_extension("wav.tmp").exists());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(bank.dir()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    #[cfg(windows)]
    assert!(std::fs::metadata(bank.dir()).unwrap().is_dir());
    assert_eq!(bank.ensure(Cue::Start).unwrap(), bank.path(Cue::Start));
    assert_eq!(std::fs::read_dir(bank.dir()).unwrap().count(), 3);
}

#[tokio::test]
async fn player_plays_once_per_cue_and_reuses_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let paths = home_paths(&dir);
    let playback = FakePlayback::default();
    let player = TonePlayer::new(&paths, true, Arc::new(playback.clone()));

    player.play(Cue::Start).await.unwrap();
    player.play(Cue::Stop).await.unwrap();
    player.play(Cue::Error).await.unwrap();
    player.play(Cue::Start).await.unwrap();
    assert_eq!(
        playback.calls(),
        vec![
            paths.cues_dir.join("start.wav"),
            paths.cues_dir.join("stop.wav"),
            paths.cues_dir.join("error.wav"),
            paths.cues_dir.join("start.wav"),
        ]
    );
    assert_eq!(std::fs::read_dir(&paths.cues_dir).unwrap().count(), 3);
}

#[tokio::test]
async fn tones_false_generates_and_plays_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = home_paths(&dir);
    let playback = FakePlayback::default();
    let mut player = TonePlayer::new(&paths, false, Arc::new(playback.clone()));

    for cue in Cue::ALL {
        player.play(cue).await.unwrap();
    }
    assert!(playback.calls().is_empty());
    assert!(
        !paths.cues_dir.exists(),
        "a disabled player generates no cache"
    );

    player.set_enabled(true);
    player.play(Cue::Start).await.unwrap();
    assert_eq!(playback.calls().len(), 1);
}

#[tokio::test]
async fn a_failing_player_warns_once_per_player_instance() {
    let dir = tempfile::tempdir().unwrap();
    let paths = home_paths(&dir);
    let playback = FakePlayback::default();
    playback.fail("pw-play is unavailable: No such file or directory");
    let player = TonePlayer::new(&paths, true, Arc::new(playback));

    player.play_quiet(Cue::Start).await;
    player.play_quiet(Cue::Stop).await;
    player.play_quiet(Cue::Error).await;
    assert_eq!(
        player.warning_count(),
        1,
        "a missing/failing player must warn only once, not on every cue"
    );
    // The fallible entry point still reports the failure without warning.
    assert!(player.play(Cue::Start).await.is_err());
    assert_eq!(player.warning_count(), 1);
}

#[tokio::test]
async fn playback_and_generation_failures_are_tolerated() {
    let dir = tempfile::tempdir().unwrap();
    let paths = home_paths(&dir);
    let playback = FakePlayback::default();
    playback.fail("no audio server");
    let player = TonePlayer::new(&paths, true, Arc::new(playback));

    let error = player.play(Cue::Start).await.unwrap_err();
    assert!(error.contains("no audio server"), "{error}");
    // The failure-tolerant entry point never panics or propagates.
    player.play_quiet(Cue::Start).await;

    // A cache path blocked by a regular file is tolerated too.
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let blocked_player = TonePlayer::at(&blocked, true, Arc::new(FakePlayback::default()));
    let error = blocked_player.play(Cue::Stop).await.unwrap_err();
    assert!(error.contains("cannot generate"), "{error}");
    blocked_player.play_quiet(Cue::Error).await;
}

#[tokio::test]
async fn cue_tones_have_the_documented_durations_and_are_valid_wavs() {
    let dir = tempfile::tempdir().unwrap();
    let paths = home_paths(&dir);
    let playback = FakePlayback::default();
    let player = TonePlayer::new(&paths, true, Arc::new(playback.clone()));
    player.play(Cue::Start).await.unwrap();
    let bytes = std::fs::read(paths.cues_dir.join("start.wav")).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(bytes.len(), 44 + 3_840 * 2);
    assert_eq!(
        Duration::from_millis(u64::from(Cue::Start.tone().duration_ms)),
        Duration::from_millis(80)
    );
}
