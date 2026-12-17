//! Opt-in real Windows desktop probes. None of these run in automated gates.
//!
//! The owner starts a disposable target (Notepad by default), keeps it
//! foreground, and explicitly runs with `--ignored`. The text is fixed sample
//! text (overridable with `WARP_SCRIBE_LIVE_PROBE_TEXT`), never a real
//! transcript or key.
#![cfg(windows)]

use warp_scribe_core::audio_windows::{CaptureReadiness, WasapiSource, capture_readiness};
use warp_scribe_core::fcitx::AddonClient as _;
use warp_scribe_core::inject::WindowProbe as _;
use warp_scribe_core::media::{Backend as _, Mpris, Playback};
use warp_scribe_core::notify::{Backend as _, Outcome, Request, SystemNotifier};
use warp_scribe_core::tones::{Cue, SystemPlayback, TonePlayer};
use warp_scribe_core::windows_input::WindowsInput;

const SAMPLE: &str = "Warp Scribe Windows Unicode: merhaba dünya — ğüşiöç — 日本語 — 🎙️";

#[test]
#[ignore = "owner-assisted live SendInput proof; types fixed sample text into the foreground app"]
fn live_unicode_into_the_expected_external_foreground_target() {
    let expected = std::env::var("WARP_SCRIBE_LIVE_PROBE_APP")
        .unwrap_or_else(|_| "notepad.exe".to_string())
        .to_ascii_lowercase();
    let text = std::env::var("WARP_SCRIBE_LIVE_PROBE_TEXT").unwrap_or_else(|_| SAMPLE.to_string());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let input = WindowsInput::system();

    let active = runtime
        .block_on(input.active())
        .expect("an external foreground target must be present");
    assert_eq!(
        active.app_id, expected,
        "refusing the live probe: foreground app is not the expected disposable target"
    );
    assert!(!active.is_own_window());

    let token = runtime
        .block_on(input.focus_token())
        .expect("the foreground target must admit a focus token");
    assert!(!token.is_empty(), "the foreground target was refused");
    runtime
        .block_on(input.commit_string_for(&token, &text))
        .expect("guarded Unicode SendInput must deliver the fixed sample text");
}

#[test]
#[ignore = "owner-assisted live WASAPI proof; briefly reads the default input device without logging or retaining samples"]
fn live_wasapi_default_input_streams_pcm16_chunks_and_stops() {
    assert_eq!(
        capture_readiness(),
        CaptureReadiness::Ready,
        "the opt-in live capture probe needs an active default input endpoint"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    // Bounded session. Samples are checked for shape only and dropped each
    // iteration: no audio is written, logged, transmitted or compared.
    let mut source =
        WasapiSource::open(Some(std::time::Duration::from_millis(1_500))).expect("start worker");
    let mut chunks = 0usize;
    let mut units = 0usize;
    runtime.block_on(async {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(3), source.next_chunk()).await
            {
                Ok(Ok(Some(chunk))) => {
                    assert_eq!(
                        chunk.len(),
                        1_600,
                        "each complete chunk is 100 ms at 16 kHz mono PCM16"
                    );
                    chunks += 1;
                    units += chunk.len();
                }
                Ok(Ok(None)) => break,
                Ok(Err(error)) => panic!("WASAPI default-input capture failed: {error}"),
                Err(_) => {
                    source.stop().await;
                    panic!("WASAPI capture produced neither a chunk nor completion within 3 s");
                }
            }
        }
    });
    runtime.block_on(source.stop());
    assert!(
        chunks >= 5,
        "expected several 100 ms chunks during the bounded 1.5 s live session, got {chunks}"
    );
    assert_eq!(units, chunks * 1_600);
    eprintln!(
        "live WASAPI default input: {chunks} complete 1600-sample chunks, {units} PCM16 samples dropped"
    );
}

#[test]
#[ignore = "owner-assisted live SMTC proof; pauses/resumes only a disposable playing browser session"]
fn live_smtc_enumerates_and_pauses_resumes_disposable_playing_session() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let backend = Mpris::new();
    let players = runtime.block_on(backend.players());
    for player in &players {
        // Deliberately omit the private track title from diagnostics.
        eprintln!(
            "live SMTC session: identity={} bus={} playback={:?} can_pause={} volume_none={}",
            player.identity,
            player.bus,
            player.playback,
            player.can_pause,
            player.volume.is_none()
        );
    }
    let Some(target) = players
        .iter()
        .find(|player| player.identity.eq_ignore_ascii_case("msedge"))
        .cloned()
    else {
        panic!("expected the isolated playing Edge session with reliable pause control");
    };
    if target.playback == Playback::Paused {
        // Make an interrupted previous probe rerunnable without relaunching
        // the disposable browser.
        assert!(runtime.block_on(backend.play(&target.bus)));
        for _ in 0..20 {
            let state = runtime.block_on(async {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                backend.state(&target.bus).await
            });
            if state
                .as_ref()
                .is_some_and(|state| state.playback == Playback::Playing)
            {
                break;
            }
        }
        assert_eq!(
            runtime
                .block_on(backend.state(&target.bus))
                .map(|s| s.playback),
            Some(Playback::Playing),
            "probe precondition: isolated Edge is playing before pause"
        );
    }
    assert!(target.volume.is_none());
    let ready = runtime
        .block_on(backend.state(&target.bus))
        .expect("session remains addressable while playing");
    assert_eq!(ready.playback, Playback::Playing);
    assert!(
        ready.can_pause,
        "a playing session with reliable pause control must expose Pause"
    );
    assert!(!runtime.block_on(backend.set_volume(&target.bus, 0.0)));

    assert!(
        runtime.block_on(backend.pause(&target.bus)),
        "SMTC TryPauseAsync must be accepted by the disposable Edge session"
    );
    let mut paused = None;
    let mut observed_pause = Vec::new();
    for _ in 0..20 {
        paused = runtime.block_on(async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            backend.state(&target.bus).await
        });
        observed_pause.push(paused.as_ref().map(|state| state.playback));
        if paused
            .as_ref()
            .is_some_and(|state| state.playback == Playback::Paused)
        {
            break;
        }
    }
    let paused = paused.expect("session remains addressable while paused");
    assert_eq!(
        paused.playback,
        Playback::Paused,
        "SMTC reported the paused state after the accepted command; observed {observed_pause:?}"
    );
    // A paused SMTC provider may disable Pause and enable Play; `can_pause`
    // mirrors the Pause control and is therefore not asserted while paused.

    assert!(
        runtime.block_on(backend.play(&target.bus)),
        "SMTC TryPlayAsync must be accepted by the disposable Edge session"
    );
    let mut resumed = None;
    let mut observed_resume = Vec::new();
    for _ in 0..20 {
        resumed = runtime.block_on(async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            backend.state(&target.bus).await
        });
        observed_resume.push(resumed.as_ref().map(|state| state.playback));
        if resumed
            .as_ref()
            .is_some_and(|state| state.playback == Playback::Playing)
        {
            break;
        }
    }
    let resumed = resumed.expect("session remains addressable after resume");
    assert_eq!(
        resumed.playback,
        Playback::Playing,
        "SMTC reported playing again after the accepted command; observed {observed_resume:?}"
    );
    eprintln!(
        "live SMTC: {} observed Playing -> Paused -> Playing; volume untouched/unavailable",
        target.identity
    );
}

#[test]
#[ignore = "owner-assisted live cue proof; briefly emits the three quiet generated cues through Windows audio output"]
fn live_cues_play_through_default_windows_audio_output() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let scratch =
        std::env::temp_dir().join(format!("warp-scribe-live-cues-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let player = TonePlayer::at(&scratch, true, std::sync::Arc::new(SystemPlayback));
    let started = std::time::Instant::now();
    for cue in Cue::ALL {
        runtime
            .block_on(player.play(cue))
            .unwrap_or_else(|error| panic!("real PlaySoundW rejected {cue:?}: {error}"));
        let path = player.bank().path(cue);
        let bytes = std::fs::read(&path).expect("generated cue remains in scratch cache");
        assert!(bytes.len() > 44, "RIFF WAV header plus samples");
        assert_eq!(player.warning_count(), 0);
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= std::time::Duration::from_millis(300),
        "three SND_SYNC cues should occupy at least their combined ~330 ms duration, took {elapsed:?}"
    );
    runtime.block_on(async {
        // Quiet worker path must also succeed on the real backend.
        player.play_quiet(Cue::Start).await;
    });
    assert_eq!(player.warning_count(), 0);
    std::fs::remove_dir_all(&scratch).expect("remove generated cue scratch cache");
    eprintln!(
        "live cues: PlaySoundW SND_SYNC accepted Start/Stop/Error plus quiet Start in {elapsed:?}; shared host output audibility not instrumented"
    );
}

#[test]
#[ignore = "owner-assisted live notification proof; shows one harmless plain Windows toast with fixed probe text"]
fn live_plain_toast_publishes_without_actions() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let backend = SystemNotifier::new();
    assert!(
        !runtime.block_on(backend.actions_supported()),
        "Windows fallback must not advertise unreliable Retry actions"
    );
    let request = Request::notice(
        "Warp Scribe Windows notification probe: plain information only. No real transcript or key.",
    );
    let outcome = runtime
        .block_on(backend.notify(&request))
        .expect("production WinRT toast publisher accepts the fixed plain notice");
    assert_eq!(
        outcome,
        Outcome::Dismissed,
        "plain fallback returns once published without claiming an action"
    );
    eprintln!(
        "live notification: WinRT publisher accepted one plain toast; actions unsupported, no action returned"
    );
}
