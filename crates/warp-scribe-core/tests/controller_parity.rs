//! T26–T28 controller integration: RetryLast/pruning/history, media engage/
//! release/recovery, tones and failure notifications, all with fake session,
//! fake MPRIS, fake cue playback and fake notification backends only.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, FileTimes, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use warp_scribe_core::control::{self, ControlConfig, CoreHandle};
use warp_scribe_core::door::{Command, DoorClient, HeldPlayerSummary, HostEvent};
use warp_scribe_core::inject::{DictationVerb, StopOutcome};
use warp_scribe_core::media::{
    Backend as MediaBackend, BackendFuture, Media, Playback, PlayerState,
};
use warp_scribe_core::notify::{
    Backend as NotifyBackend, NotifyError, NotifyFuture, Outcome as NotifyOutcome, Request,
};
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::provider::ProviderError;
use warp_scribe_core::recovery::{RetryAction, RetryResult};
use warp_scribe_core::session::{Phase, Pump, SessionControl, SessionError, Snapshot};
use warp_scribe_core::settings::Settings;
use warp_scribe_core::spool::Spool;
use warp_scribe_core::usage;

const BUS: &str = "org.mpris.MediaPlayer2.spotify";

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Shared {
    phase: Arc<Mutex<Phase>>,
    snapshot: Arc<Mutex<Snapshot>>,
    calls: Arc<Mutex<Vec<String>>>,
    last_outcome: Arc<Mutex<Option<StopOutcome>>>,
    stop_outcome: Arc<Mutex<Option<StopOutcome>>>,
    start_error: Arc<Mutex<Option<String>>>,
    stop_error: Arc<Mutex<Option<String>>>,
    pump_error: Arc<Mutex<Option<String>>>,
    failure_spool: Arc<Mutex<Option<PathBuf>>>,
    retry_results: Arc<Mutex<VecDeque<RetryResult>>>,
    retry_calls: Arc<AtomicUsize>,
    retry_remove: Arc<Mutex<Option<PathBuf>>>,
    applied: Arc<Mutex<Vec<Settings>>>,
    /// Scripted async stop: `stop_capture` enters Finalising and `pump` waits
    /// for this gate before finishing the take.
    async_stop: Arc<AtomicBool>,
    finish_gate: Arc<tokio::sync::Semaphore>,
}

impl Shared {
    fn new() -> Self {
        Self {
            phase: Arc::new(Mutex::new(Phase::Idle)),
            snapshot: Arc::new(Mutex::new(Snapshot {
                phase: Phase::Idle,
                elapsed: Duration::ZERO,
                phase_elapsed: Duration::ZERO,
                model: "scribe_v3_live".to_string(),
                last_error: None,
                last_transcript: None,
                spool: None,
            })),
            calls: Arc::new(Mutex::new(Vec::new())),
            last_outcome: Arc::new(Mutex::new(None)),
            stop_outcome: Arc::new(Mutex::new(None)),
            start_error: Arc::new(Mutex::new(None)),
            stop_error: Arc::new(Mutex::new(None)),
            pump_error: Arc::new(Mutex::new(None)),
            failure_spool: Arc::new(Mutex::new(None)),
            retry_results: Arc::new(Mutex::new(VecDeque::new())),
            retry_calls: Arc::new(AtomicUsize::new(0)),
            retry_remove: Arc::new(Mutex::new(None)),
            applied: Arc::new(Mutex::new(Vec::new())),
            async_stop: Arc::new(AtomicBool::new(false)),
            finish_gate: Arc::new(tokio::sync::Semaphore::new(0)),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn set_failure(&self, error: &str, spool: Option<&Path>) {
        *self.start_error.lock().unwrap() = Some(error.to_string());
        *self.failure_spool.lock().unwrap() = spool.map(Path::to_path_buf);
    }

    fn fail_now(&self, error: &str) {
        *self.phase.lock().unwrap() = Phase::Error;
        let mut snapshot = self.snapshot.lock().unwrap();
        snapshot.phase = Phase::Error;
        snapshot.last_error = Some(format!("cannot reach ElevenLabs: {error}"));
        snapshot.spool = self.failure_spool.lock().unwrap().clone();
        *self.last_outcome.lock().unwrap() = None;
    }
}

#[derive(Clone)]
struct FakeSession {
    shared: Shared,
}

impl SessionControl for FakeSession {
    async fn start(&mut self, verb: DictationVerb) -> Result<(), SessionError> {
        if *self.shared.phase.lock().unwrap() == Phase::Finalising {
            return Err(SessionError::Busy);
        }
        self.shared
            .calls
            .lock()
            .unwrap()
            .push(format!("start:{verb:?}"));
        if let Some(error) = self.shared.start_error.lock().unwrap().take() {
            self.shared.fail_now(&error);
            return Err(SessionError::Provider(ProviderError::Connect(error)));
        }
        *self.shared.phase.lock().unwrap() = Phase::Recording;
        *self.shared.last_outcome.lock().unwrap() = None;
        let mut snapshot = self.shared.snapshot.lock().unwrap();
        snapshot.phase = Phase::Recording;
        snapshot.last_error = None;
        snapshot.spool = None;
        Ok(())
    }

    async fn pump(&mut self) -> Result<Pump, SessionError> {
        if *self.shared.phase.lock().unwrap() == Phase::Finalising {
            let gate = self.shared.finish_gate.clone();
            let _ = gate.acquire().await;
            *self.shared.phase.lock().unwrap() = Phase::Idle;
            let mut snapshot = self.shared.snapshot.lock().unwrap();
            snapshot.phase = Phase::Idle;
            snapshot.spool = None;
            return Ok(Pump::Finished);
        }
        if *self.shared.phase.lock().unwrap() != Phase::Recording {
            return Ok(Pump::Finished);
        }
        if let Some(error) = self.shared.pump_error.lock().unwrap().take() {
            self.shared.fail_now(&error);
            return Err(SessionError::Provider(ProviderError::Connect(error)));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        Ok(Pump::Continue)
    }

    async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        self.shared.calls.lock().unwrap().push("stop".to_string());
        if let Some(error) = self.shared.stop_error.lock().unwrap().take() {
            self.shared.fail_now(&error);
            return Err(SessionError::Provider(ProviderError::Connect(error)));
        }
        let phase = *self.shared.phase.lock().unwrap();
        if matches!(phase, Phase::Idle | Phase::Error) {
            return Ok(self.status());
        }
        *self.shared.phase.lock().unwrap() = Phase::Idle;
        let mut snapshot = self.shared.snapshot.lock().unwrap();
        snapshot.phase = Phase::Idle;
        snapshot.spool = None;
        let outcome = self
            .shared
            .stop_outcome
            .lock()
            .unwrap()
            .unwrap_or(StopOutcome::Committed);
        *self.shared.last_outcome.lock().unwrap() = Some(outcome);
        Ok(snapshot.clone())
    }

    async fn stop_capture(&mut self) -> Result<(), SessionError> {
        if !self.shared.async_stop.load(Ordering::SeqCst) {
            return self.stop().await.map(|_| ());
        }
        self.shared
            .calls
            .lock()
            .unwrap()
            .push("stop_capture".to_string());
        let phase = *self.shared.phase.lock().unwrap();
        if matches!(phase, Phase::Idle | Phase::Error | Phase::Finalising) {
            return Ok(());
        }
        *self.shared.phase.lock().unwrap() = Phase::Finalising;
        self.shared.snapshot.lock().unwrap().phase = Phase::Finalising;
        Ok(())
    }

    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), SessionError> {
        self.shared
            .calls
            .lock()
            .unwrap()
            .push(format!("keyterms:{}", keyterms.join(",")));
        Ok(())
    }

    async fn cancel(&mut self) {
        self.shared.calls.lock().unwrap().push("cancel".to_string());
        *self.shared.phase.lock().unwrap() = Phase::Idle;
        self.shared.snapshot.lock().unwrap().phase = Phase::Idle;
        *self.shared.last_outcome.lock().unwrap() = None;
    }

    async fn abort_connecting(&mut self) {
        self.shared.calls.lock().unwrap().push("abort".to_string());
        *self.shared.phase.lock().unwrap() = Phase::Idle;
        self.shared.snapshot.lock().unwrap().phase = Phase::Idle;
        *self.shared.last_outcome.lock().unwrap() = None;
    }

    fn status(&self) -> Snapshot {
        self.shared.snapshot.lock().unwrap().clone()
    }

    fn phase(&self) -> Phase {
        *self.shared.phase.lock().unwrap()
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.shared.applied.lock().unwrap().push(settings.clone());
    }

    fn last_outcome(&self) -> Option<StopOutcome> {
        *self.shared.last_outcome.lock().unwrap()
    }

    async fn retry_last(&mut self) -> RetryResult {
        self.shared.retry_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(path) = self.shared.retry_remove.lock().unwrap().take() {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(path.with_extension("txt"));
        }
        self.shared
            .retry_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(RetryResult::no_take)
    }
}

#[derive(Clone)]
struct FakeMedia {
    players: Arc<Mutex<Vec<PlayerState>>>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl FakeMedia {
    fn one_playing() -> Self {
        Self {
            players: Arc::new(Mutex::new(vec![PlayerState {
                bus: BUS.to_string(),
                identity: "Spotify".to_string(),
                title: Some("PRIVATE TRACK TITLE".to_string()),
                playback: Playback::Playing,
                can_pause: true,
                volume: Some(0.8),
            }])),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn empty() -> Self {
        Self {
            players: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn state(&self) -> PlayerState {
        self.players
            .lock()
            .unwrap()
            .iter()
            .find(|player| player.bus == BUS)
            .cloned()
            .expect("fake player exists")
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl MediaBackend for FakeMedia {
    fn players<'a>(&'a self) -> BackendFuture<'a, Vec<PlayerState>> {
        Box::pin(async move { self.players.lock().unwrap().clone() })
    }

    fn state<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, Option<PlayerState>> {
        Box::pin(async move {
            self.players
                .lock()
                .unwrap()
                .iter()
                .find(|player| player.bus == bus)
                .cloned()
        })
    }

    fn pause<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("pause:{bus}"));
            let mut players = self.players.lock().unwrap();
            let Some(player) = players.iter_mut().find(|player| player.bus == bus) else {
                return false;
            };
            player.playback = Playback::Paused;
            true
        })
    }

    fn play<'a>(&'a self, bus: &'a str) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("play:{bus}"));
            let mut players = self.players.lock().unwrap();
            let Some(player) = players.iter_mut().find(|player| player.bus == bus) else {
                return false;
            };
            player.playback = Playback::Playing;
            true
        })
    }

    fn set_volume<'a>(&'a self, bus: &'a str, volume: f64) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("volume:{bus}:{volume}"));
            let mut players = self.players.lock().unwrap();
            let Some(player) = players.iter_mut().find(|player| player.bus == bus) else {
                return false;
            };
            player.volume = Some(volume);
            true
        })
    }
}

#[derive(Clone)]
struct FakeNotify {
    supported: Arc<AtomicBool>,
    action: Arc<Mutex<Option<String>>>,
    requests: Arc<Mutex<Vec<Request>>>,
    fail: Arc<AtomicBool>,
}

impl FakeNotify {
    fn new(supported: bool, action: Option<&str>) -> Self {
        Self {
            supported: Arc::new(AtomicBool::new(supported)),
            action: Arc::new(Mutex::new(action.map(str::to_string))),
            requests: Arc::new(Mutex::new(Vec::new())),
            fail: Arc::new(AtomicBool::new(false)),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl NotifyBackend for FakeNotify {
    fn actions_supported<'a>(&'a self) -> NotifyFuture<'a, bool> {
        let supported = self.supported.load(Ordering::SeqCst);
        Box::pin(async move { supported })
    }

    fn notify<'a>(
        &'a self,
        request: &'a Request,
    ) -> NotifyFuture<'a, Result<NotifyOutcome, NotifyError>> {
        let requests = self.requests.clone();
        let action = self.action.lock().unwrap().clone();
        let fail = self.fail.load(Ordering::SeqCst);
        let request = request.clone();
        Box::pin(async move {
            requests.lock().unwrap().push(request);
            if fail {
                return Err(NotifyError::Failed("daemon unavailable".to_string()));
            }
            Ok(match action {
                Some(id) => NotifyOutcome::Action(id),
                None => NotifyOutcome::Dismissed,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Running {
    handle: CoreHandle,
    paths: Paths,
    state: Shared,
    host: Receiver<HostEvent>,
    media: FakeMedia,
    notifier: FakeNotify,
    _dir: tempfile::TempDir,
}

fn start_fixture_with(
    settings: Option<Settings>,
    setup: impl FnOnce(&Paths),
    configure: impl FnOnce(ControlConfig, &FakeMedia, &FakeNotify) -> ControlConfig,
) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let env = Env::new([
        ("HOME", home.to_string_lossy().into_owned()),
        ("ELEVENLABS_API_KEY", "fixture-secret-key".to_string()),
    ]);
    let paths = Paths::for_home(&home);
    if let Some(settings) = settings {
        settings.save(&paths.settings_file).unwrap();
    }
    setup(&paths);
    let state = Shared::new();
    let media = FakeMedia::one_playing();
    let notifier = FakeNotify::new(true, None);
    let (tx, rx) = std::sync::mpsc::channel();
    let config = ControlConfig::new(env)
        .with_host_events(tx)
        .with_media(Arc::new(media.clone()))
        .with_media_verify(Duration::ZERO)
        .with_media_resume_delay(Duration::from_millis(150))
        .with_notifications(Arc::new(notifier.clone()));
    let config = configure(config, &media, &notifier);
    let handle = control::start(
        FakeSession {
            shared: state.clone(),
        },
        config,
    )
    .unwrap();
    Running {
        handle,
        paths,
        state,
        host: rx,
        media,
        notifier,
        _dir: dir,
    }
}

fn start_fixture(
    configure: impl FnOnce(ControlConfig, &FakeMedia, &FakeNotify) -> ControlConfig,
) -> Running {
    start_fixture_with(None, |_| {}, configure)
}

fn client(running: &Running) -> DoorClient {
    DoorClient::from_paths(&running.paths).unwrap()
}

fn wait_until(what: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("timed out waiting for {what}");
}

fn wait_for_event(rx: &Receiver<HostEvent>, predicate: impl Fn(&HostEvent) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(event) if predicate(&event) => return,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    panic!("timed out waiting for host event");
}

fn make_take(dir: &Path, modified: SystemTime) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let mut spool = Spool::create(dir).unwrap();
    spool.write(&[1i16; 1600]).unwrap();
    let path = spool.finish().unwrap();
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    path
}

fn pasted_result(text: &str, take: &Path) -> RetryResult {
    RetryResult {
        action: RetryAction::Pasted,
        text: text.to_string(),
        take: Some(take.to_path_buf()),
        transcript: Some(take.with_extension("txt")),
        error: None,
        model: Some("scribe_v3".to_string()),
        duration: Duration::from_millis(500),
    }
}

// ---------------------------------------------------------------------------
// Status contract + commands
// ---------------------------------------------------------------------------

#[test]
fn command_surface_and_status_contract_fields_are_stable() {
    assert_eq!(Command::RetryLast.as_str(), "retry_last");
    assert_eq!(Command::MediaResume.as_str(), "media_resume");
    assert_eq!(Command::parse("retry_last"), Some(Command::RetryLast));
    assert_eq!(Command::parse("media_resume"), Some(Command::MediaResume));
    assert!(Command::ALL.contains(&Command::RetryLast));
    assert!(Command::ALL.contains(&Command::MediaResume));

    let running = start_fixture(|config, _, _| config);
    let snapshot = running.handle.snapshot();
    assert_eq!(snapshot.last_outcome, None);
    assert!(!snapshot.retry_available);
    assert_eq!(snapshot.held_players, Vec::<HeldPlayerSummary>::new());
    assert_eq!(running.handle.last_outcome(), None);
    assert!(!running.handle.retry_available());
    assert!(running.handle.held_players().is_empty());

    let response = client(&running).status().unwrap();
    assert!(response.ok);
    let status = response.status.unwrap();
    assert_eq!(status.last_outcome, None);
    assert!(!status.retry_available);
    assert!(status.held_players.is_empty());
    let json = serde_json::to_value(&status).unwrap();
    assert!(json.get("last_outcome").is_some());
    assert!(json.get("retry_available").is_some());
    assert!(json.get("held_players").is_some());
    wait_for_event(&running.host, |event| {
        matches!(
            event,
            HostEvent::Status(status)
                if status.last_outcome.is_none()
                    && !status.retry_available
                    && status.held_players.is_empty()
        )
    });
}

#[test]
fn last_outcome_reports_committed_copied_nothing_and_clears_on_failure() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);

    for (outcome, expected) in [
        (StopOutcome::Committed, "committed"),
        (StopOutcome::Copied, "copied"),
        (StopOutcome::Nothing, "nothing"),
    ] {
        *running.state.stop_outcome.lock().unwrap() = Some(outcome);
        assert!(client.start().unwrap().ok);
        let stopped = client.stop().unwrap();
        assert!(stopped.ok);
        let status = stopped.status.unwrap();
        assert_eq!(status.phase, "idle");
        assert_eq!(status.last_outcome.as_deref(), Some(expected));
        assert_eq!(running.handle.last_outcome().as_deref(), Some(expected));
    }

    running.state.set_failure("network down", None);
    let failed = client.start().unwrap();
    assert!(!failed.ok);
    let status = client.status().unwrap().status.unwrap();
    assert_eq!(status.phase, "error");
    assert_eq!(status.last_outcome, None);
    assert!(status.last_error.unwrap().contains("network down"));
    let calls = running.state.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.as_str() == "start:Start")
            .count(),
        4,
        "three successful starts plus the failed attempt"
    );
    assert_eq!(
        calls.iter().filter(|call| call.as_str() == "stop").count(),
        3
    );
}

#[test]
fn core_handle_enqueues_retry_and_media_resume_commands() {
    let running = start_fixture(|config, _, _| config);
    let take = make_take(&running.paths.recordings_dir, SystemTime::now());
    *running.state.retry_results.lock().unwrap() = VecDeque::from([pasted_result("metin", &take)]);
    *running.state.retry_remove.lock().unwrap() = Some(take.clone());

    assert!(running.handle.retry_last());
    // The fake session removes the WAV; the controller records history once.
    wait_until("retry command from handle", || {
        running.handle.history().lock().unwrap().len() == 1 && !running.handle.retry_available()
    });
    assert!(!running.handle.retry_available());
    assert_eq!(running.state.retry_calls.load(Ordering::SeqCst), 1);

    assert!(running.handle.media_resume());
    wait_until("media resume command from handle", || {
        running.handle.snapshot().held_players.is_empty()
    });
}

// ---------------------------------------------------------------------------
// T26: retry history/usage/prune/status
// ---------------------------------------------------------------------------

#[test]
fn retry_last_records_history_and_usage_once_and_reports_no_transcript() {
    let running = start_fixture(|config, _, _| config);
    let take = make_take(&running.paths.recordings_dir, SystemTime::now());
    wait_until("retry_available after failed take scan", || {
        running.handle.snapshot().retry_available
    });
    *running.state.retry_results.lock().unwrap() =
        VecDeque::from([pasted_result("gizli metin", &take)]);
    *running.state.retry_remove.lock().unwrap() = Some(take.clone());

    let first = client(&running).retry_last().unwrap();
    assert!(first.ok, "{first:?}");
    let note = first.note.clone().unwrap();
    assert!(note.contains("pasted 11 characters"), "{note}");
    assert!(!note.contains("gizli metin"), "{note}");
    assert!(!note.contains("fixture-secret-key"), "{note}");
    let status = first.status.unwrap();
    assert!(!status.retry_available);
    assert!(
        !serde_json::to_string(&status)
            .unwrap()
            .contains("gizli metin")
    );

    let entries = running.handle.history().lock().unwrap().entries().to_vec();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "gizli metin");
    assert_eq!(entries[0].source.as_deref(), Some("retry-last"));
    assert_eq!(entries[0].outcome.as_deref(), Some("recovered"));
    assert_eq!(entries[0].model, "scribe_v3");
    assert_eq!(entries[0].duration_ms, 500);
    let report = usage::Report::from_entries(&entries, warp_scribe_core::history::now_ms());
    assert_eq!(report.all.dictations, 1);
    assert_eq!(report.all.duration_ms, 500);

    // A second retry is a quiet success (NoTake): no second delivery, no
    // second history entry and no usage double-count.
    let second = client(&running).retry_last().unwrap();
    assert!(second.ok);
    assert_eq!(
        second.note.as_deref(),
        Some("No failed recording to retry.")
    );
    assert_eq!(running.handle.history().lock().unwrap().entries().len(), 1);
    let entries = running.handle.history().lock().unwrap().entries().to_vec();
    let report = usage::Report::from_entries(&entries, warp_scribe_core::history::now_ms());
    assert_eq!(report.all.dictations, 1);
    assert_eq!(running.state.retry_calls.load(Ordering::SeqCst), 2);

    // A failed retry reports its sentence without a transcript and adds nothing.
    *running.state.retry_results.lock().unwrap() = VecDeque::from([RetryResult {
        action: RetryAction::Failed,
        text: String::new(),
        take: None,
        transcript: None,
        error: Some("no ElevenLabs API key; run `warp-scribe-cli config check`".to_string()),
        model: None,
        duration: Duration::ZERO,
    }]);
    let failed = client(&running).retry_last().unwrap();
    assert!(!failed.ok);
    assert!(
        failed
            .error
            .as_deref()
            .unwrap()
            .contains("no ElevenLabs API key")
    );
    assert_eq!(running.handle.history().lock().unwrap().entries().len(), 1);
}

#[test]
fn retry_last_is_refused_while_a_take_is_active() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    let refused = client.retry_last().unwrap();
    assert!(!refused.ok);
    assert!(
        refused
            .error
            .as_deref()
            .unwrap()
            .contains("stop the current dictation")
    );
    assert_eq!(running.state.retry_calls.load(Ordering::SeqCst), 0);
    assert!(client.stop().unwrap().ok);
}

#[test]
fn prune_runs_at_startup_and_on_take_completion_and_keeps_the_newest_failed() {
    let old_finished: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let newest_failed: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let setup_old = old_finished.clone();
    let setup_failed = newest_failed.clone();
    let running = start_fixture_with(
        None,
        move |paths| {
            let now = SystemTime::now();
            let old = make_take(
                &paths.recordings_dir,
                now - Duration::from_secs(8 * 24 * 60 * 60),
            );
            fs::write(old.with_extension("txt"), "kept transcript\n").unwrap();
            let failed = make_take(&paths.recordings_dir, now - Duration::from_secs(60));
            *setup_old.lock().unwrap() = Some(old);
            *setup_failed.lock().unwrap() = Some(failed);
        },
        |config, _, _| config,
    );
    let old = old_finished.lock().unwrap().clone().unwrap();
    let newest = newest_failed.lock().unwrap().clone().unwrap();
    assert!(!old.exists(), "expired finished WAV is pruned at startup");
    assert!(
        old.with_extension("txt").exists(),
        "transcript is never pruned"
    );
    assert!(newest.exists(), "the newest failed take is protected");
    assert!(running.handle.snapshot().retry_available);

    // A take completion also prunes: create another expired finished WAV
    // while idle, run a take, and it is gone after stop.
    let expired = make_take(
        &running.paths.recordings_dir,
        SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60),
    );
    fs::write(expired.with_extension("txt"), "old\n").unwrap();
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert!(client.stop().unwrap().ok);
    assert!(
        !expired.exists(),
        "take completion prunes expired recordings"
    );
    assert!(newest.exists());
}

// ---------------------------------------------------------------------------
// T27: media driver
// ---------------------------------------------------------------------------

#[test]
fn media_engages_before_capture_holds_status_and_releases_after_the_delay() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert_eq!(running.media.state().playback, Playback::Playing);
    assert!(running.media.calls().is_empty());

    let started = client.start().unwrap();
    assert!(started.ok, "{started:?}");
    assert_eq!(running.media.state().playback, Playback::Paused);
    let held = started.status.unwrap().held_players;
    assert_eq!(
        held,
        vec![HeldPlayerSummary {
            identity: "Spotify".to_string(),
            mode: "paused".to_string(),
        }]
    );
    assert_eq!(
        running.media.calls(),
        vec![format!("pause:{BUS}")],
        "media is paused before capture starts"
    );
    let status_json = serde_json::to_string(&running.handle.snapshot()).unwrap();
    assert!(
        !status_json.contains("PRIVATE TRACK TITLE"),
        "{status_json}"
    );
    assert!(!status_json.contains(BUS), "{status_json}");

    let stopped = client.stop().unwrap();
    assert!(stopped.ok);
    // The 2s production delay is configured to 150 ms here: immediately after
    // stop the player is still held, then it is released.
    assert_eq!(running.media.state().playback, Playback::Paused);
    wait_until("media release after configured delay", || {
        running.media.state().playback == Playback::Playing
    });
    wait_until("held players disappear from status", || {
        running.handle.snapshot().held_players.is_empty()
    });
    assert!(
        running
            .media
            .calls()
            .iter()
            .any(|call| call == &format!("play:{BUS}"))
    );
}

#[test]
fn a_finalising_take_releases_media_and_refuses_a_second_start() {
    let running = start_fixture(|config, _, _| config);
    running.state.async_stop.store(true, Ordering::SeqCst);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert_eq!(running.media.state().playback, Playback::Paused);

    let stopped = client.stop().unwrap();
    assert!(stopped.ok, "{stopped:?}");
    assert_eq!(
        stopped.status.as_ref().unwrap().phase,
        "finalising",
        "stop returns as soon as capture ends, before transcription finishes"
    );
    wait_for_event(
        &running.host,
        |event| matches!(event, HostEvent::Status(status) if status.phase == "finalising"),
    );

    // Media returns after the configured delay while finalisation is still
    // blocked on the finish gate.
    wait_until("media release while finalising", || {
        running.media.state().playback == Playback::Playing
    });
    assert_eq!(running.handle.snapshot().phase, "finalising");

    // Right Alt again while the first take is finalising must not start a
    // second recording.
    let second = client.start().unwrap();
    assert!(
        !second.ok,
        "a finalising take must refuse a new start: {second:?}"
    );
    assert_eq!(running.handle.snapshot().phase, "finalising");
    let stop_again = client.stop().unwrap();
    assert!(stop_again.ok);
    assert_eq!(running.handle.snapshot().phase, "finalising");

    // Let the finish steps complete; the phase becomes Idle and no queued
    // second take starts.
    running.state.finish_gate.add_permits(1);
    wait_until("finalisation completes", || {
        running.handle.snapshot().phase == "idle"
    });
    assert_eq!(running.media.state().playback, Playback::Playing);
}

#[test]
fn a_second_take_within_the_release_window_keeps_the_media_hold() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert!(client.stop().unwrap().ok);
    // Start again inside the 150 ms release window.
    assert!(client.start().unwrap().ok);
    std::thread::sleep(Duration::from_millis(320));
    assert_eq!(
        running.media.state().playback,
        Playback::Paused,
        "the old delayed release must not resume the second take"
    );
    assert!(!running.handle.snapshot().held_players.is_empty());
    assert!(client.stop().unwrap().ok);
    wait_until("second take release", || {
        running.media.state().playback == Playback::Playing
    });
}

#[test]
fn turning_pause_media_off_during_the_release_delay_still_releases_held_players() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert!(client.stop().unwrap().ok);
    // The release timer (150 ms in this fixture) is now pending; a live
    // settings update disables future media pauses while it waits.
    let mut changes = BTreeMap::new();
    changes.insert("pause_media".to_string(), "false".to_string());
    assert!(client.settings_set(changes).unwrap().ok);
    wait_until("pending release after pause_media disabled", || {
        running.media.state().playback == Playback::Playing
    });
    wait_until("held players cleared", || {
        running.handle.snapshot().held_players.is_empty()
    });
    assert!(!running.paths.media_pause_file.exists());
}

#[test]
fn media_resume_command_resumes_immediately_and_is_idempotent() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert_eq!(running.media.state().playback, Playback::Paused);

    let resumed = client.media_resume().unwrap();
    assert!(resumed.ok);
    assert_eq!(resumed.note.as_deref(), Some("media resumed"));
    assert_eq!(running.media.state().playback, Playback::Playing);
    assert!(resumed.status.unwrap().held_players.is_empty());
    assert!(!running.paths.media_pause_file.exists());

    let again = client.media_resume().unwrap();
    assert!(again.ok);
    assert_eq!(again.note.as_deref(), Some("no media is being held"));
}

#[test]
fn media_quit_releases_held_players_immediately() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert_eq!(running.media.state().playback, Playback::Paused);
    let quit = client.quit().unwrap();
    assert!(quit.ok);
    assert_eq!(
        running.media.state().playback,
        Playback::Playing,
        "explicit quit gives media back without waiting for the delay"
    );
    assert!(!running.paths.media_pause_file.exists());
    wait_until("core exit after quit", || running.handle.is_finished());
}

#[test]
fn media_errors_or_no_players_never_fail_dictation() {
    let running = start_fixture(|config, _, _| {
        let empty = Arc::new(FakeMedia::empty());
        config.with_media(empty)
    });
    let client = client(&running);
    let started = client.start().unwrap();
    assert!(started.ok);
    assert!(started.status.unwrap().held_players.is_empty());
    assert!(client.stop().unwrap().ok);
}

#[tokio::test]
async fn pause_media_false_does_not_engage_but_still_recovers_an_old_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let paths = Paths::for_home(&home);
    let media = FakeMedia::one_playing();
    let old_media = Media::new_with_backend(&Settings::default(), &paths, Arc::new(media.clone()))
        .verify_delay(Duration::ZERO);
    assert!(old_media.engage().await);
    assert_eq!(media.state().playback, Playback::Paused);
    assert!(paths.media_pause_file.exists());
    let calls_before = media.calls().len();

    let settings = Settings {
        pause_media: false,
        ..Settings::default()
    };
    settings.save(&paths.settings_file).unwrap();
    let state = Shared::new();
    let (tx, _rx) = std::sync::mpsc::channel();
    let env = Env::new([("HOME", home.to_string_lossy().into_owned())]);
    let config = ControlConfig::new(env)
        .with_host_events(tx)
        .with_media(Arc::new(media.clone()))
        .with_media_verify(Duration::ZERO);
    let handle = control::start(
        FakeSession {
            shared: state.clone(),
        },
        config,
    )
    .unwrap();
    // Startup recovery ran before ready and released the crash ticket even
    // though pause_media is disabled.
    assert_eq!(media.state().playback, Playback::Playing);
    assert!(!paths.media_pause_file.exists());
    assert!(calls_before > 0);

    let client = DoorClient::from_paths(&paths).unwrap();
    let calls_after_startup = media.calls().len();
    let started = client.start().unwrap();
    assert!(started.ok);
    assert_eq!(media.state().playback, Playback::Playing);
    assert!(
        !media.calls()[calls_after_startup..]
            .iter()
            .any(|call| call.starts_with("pause:")),
        "pause_media=false must not pause new takes"
    );
    assert!(started.status.unwrap().held_players.is_empty());
    assert!(client.stop().unwrap().ok);
    handle.shutdown();
}

#[test]
fn failed_retry_with_text_records_history_and_usage_exactly_once() {
    let running = start_fixture(|config, _, _| config);
    let take = make_take(&running.paths.recordings_dir, SystemTime::now());
    wait_until("retry available", || {
        running.handle.snapshot().retry_available
    });
    // Recovery writes an empty private marker and keeps the WAV when both
    // insertion paths fail; the text is returned in the result for history.
    fs::write(take.with_extension("txt"), b"").unwrap();
    *running.state.retry_results.lock().unwrap() = VecDeque::from([RetryResult {
        action: RetryAction::Failed,
        text: "kurtarılan metin".to_string(),
        take: Some(take.clone()),
        transcript: Some(take.with_extension("txt")),
        error: Some(
            "cannot paste the transcript: no focus; the transcript is recorded in history when history is enabled"
                .to_string(),
        ),
        model: Some("scribe_v3".to_string()),
        duration: Duration::from_millis(700),
    }]);
    let failed = client(&running).retry_last().unwrap();
    assert!(!failed.ok);
    assert!(
        failed
            .error
            .as_deref()
            .unwrap()
            .contains("the transcript is recorded in history when history is enabled")
    );
    assert!(
        !failed
            .error
            .as_deref()
            .unwrap()
            .contains("kurtarılan metin")
    );
    assert!(take.exists(), "failed insertion keeps the WAV");
    assert_eq!(fs::metadata(take.with_extension("txt")).unwrap().len(), 0);

    let entries = running.handle.history().lock().unwrap().entries().to_vec();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "kurtarılan metin");
    assert_eq!(entries[0].source.as_deref(), Some("retry-last"));
    assert_eq!(entries[0].outcome.as_deref(), Some("recovered"));
    let report = usage::Report::from_entries(&entries, warp_scribe_core::history::now_ms());
    assert_eq!(report.all.dictations, 1);
    assert_eq!(report.all.duration_ms, 700);

    // The finished marker makes a second retry quiet NoTake: no second history
    // entry, no second delivery/usage.
    let second = client(&running).retry_last().unwrap();
    assert!(second.ok);
    assert_eq!(running.handle.history().lock().unwrap().entries().len(), 1);
    let entries = running.handle.history().lock().unwrap().entries().to_vec();
    let report = usage::Report::from_entries(&entries, warp_scribe_core::history::now_ms());
    assert_eq!(report.all.dictations, 1);
}

#[test]
fn live_settings_set_toggles_media_pause_and_tones() {
    let running = start_fixture(|config, _, _| config);
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert_eq!(running.media.state().playback, Playback::Paused);
    assert!(client.media_resume().unwrap().ok);
    assert_eq!(running.media.state().playback, Playback::Playing);
    assert!(client.stop().unwrap().ok);

    let mut changes = BTreeMap::new();
    changes.insert("pause_media".to_string(), "false".to_string());
    changes.insert("tones".to_string(), "false".to_string());
    assert!(client.settings_set(changes).unwrap().ok);
    let applied = running
        .state
        .applied
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("settings applied");
    assert!(!applied.pause_media);
    assert!(!applied.tones);
    let calls_before = running.media.calls().len();
    assert!(client.start().unwrap().ok);
    assert_eq!(
        running.media.state().playback,
        Playback::Playing,
        "turning pause_media off live must stop new engages"
    );
    assert!(
        !running.media.calls()[calls_before..]
            .iter()
            .any(|call| call.starts_with("pause:")),
        "{:?}",
        running.media.calls()
    );
    assert!(client.stop().unwrap().ok);

    let mut changes = BTreeMap::new();
    changes.insert("pause_media".to_string(), "true".to_string());
    changes.insert("tones".to_string(), "true".to_string());
    assert!(client.settings_set(changes).unwrap().ok);
    let applied = running
        .state
        .applied
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("settings applied");
    assert!(applied.pause_media);
    assert!(applied.tones);
    assert!(client.start().unwrap().ok);
    assert_eq!(
        running.media.state().playback,
        Playback::Paused,
        "turning pause_media back on live must engage the next take"
    );
    assert!(client.stop().unwrap().ok);
}

// ---------------------------------------------------------------------------
// T28: tones + notifications
// ---------------------------------------------------------------------------

#[test]
fn notifications_show_once_per_failed_take_and_route_retry_when_supported() {
    let running = start_fixture(|config, _, notifier| {
        notifier.supported.store(true, Ordering::SeqCst);
        *notifier.action.lock().unwrap() = Some("retry".to_string());
        config
    });
    let take = make_take(&running.paths.recordings_dir, SystemTime::now());
    *running.state.retry_results.lock().unwrap() =
        VecDeque::from([pasted_result("kurtarılan", &take)]);
    *running.state.retry_remove.lock().unwrap() = Some(take.clone());
    running.state.set_failure("network down", Some(&take));

    let client = client(&running);
    let failed = client.start().unwrap();
    assert!(!failed.ok);

    // The fake notification backend returns the Retry action; the controller
    // enqueues RetryLast and records the recovered text once.
    wait_until("retry action routed to controller", || {
        running.state.retry_calls.load(Ordering::SeqCst) == 1
            && running.handle.history().lock().unwrap().len() == 1
    });
    let requests = running.notifier.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].summary, "Dictation failed");
    assert_eq!(requests[0].app_name, "Warp Scribe");
    assert_eq!(requests[0].actions.len(), 1);
    assert_eq!(requests[0].actions[0].id, "retry");
    assert!(requests[0].body.contains("network down"));
    assert!(!requests[0].body.contains("kurtarılan"));
    assert!(!requests[0].body.contains("fixture-secret-key"));
    assert!(running.handle.history().lock().unwrap().entries()[0].text == "kurtarılan");

    // Waiting through several media ticks must not re-notify for the same
    // failed take.
    std::thread::sleep(Duration::from_millis(450));
    assert_eq!(running.notifier.requests().len(), 1);
    assert_eq!(running.state.retry_calls.load(Ordering::SeqCst), 1);

    // A later explicit retry is a quiet no-take and does not duplicate history.
    let no_take = client.retry_last().unwrap();
    assert!(no_take.ok);
    assert_eq!(running.handle.history().lock().unwrap().entries().len(), 1);
}

#[test]
fn notifications_fall_back_plain_when_actions_are_unsupported() {
    let running = start_fixture(|config, _, notifier| {
        notifier.supported.store(false, Ordering::SeqCst);
        config
    });
    running.state.set_failure("network down", None);
    let failed = client(&running).start().unwrap();
    assert!(!failed.ok);
    wait_until("plain notification", || {
        !running.notifier.requests().is_empty()
    });
    let requests = running.notifier.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].actions.is_empty());
    assert_eq!(running.state.retry_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn notifications_still_show_with_popup_and_tones_off() {
    let settings = Settings {
        show_popup: false,
        tones: false,
        ..Settings::default()
    };
    let running = start_fixture_with(
        Some(settings),
        |_| {},
        |config, _, notifier| {
            notifier.supported.store(false, Ordering::SeqCst);
            config
        },
    );
    running.state.set_failure("network down", None);
    assert!(!client(&running).start().unwrap().ok);
    wait_until("failure notification with popup/tones off", || {
        running.notifier.requests().len() == 1
    });
}

#[test]
fn notification_backend_failure_does_not_fail_the_core() {
    let running = start_fixture(|config, _, notifier| {
        notifier.fail.store(true, Ordering::SeqCst);
        config
    });
    running.state.set_failure("network down", None);
    let failed = client(&running).start().unwrap();
    assert!(!failed.ok);
    wait_until("attempted notification", || {
        running.notifier.requests().len() == 1
    });
    assert!(client(&running).ping().unwrap().ok);
}

#[test]
fn pump_error_notification_fires_once_and_never_includes_transcript_text() {
    let running = start_fixture(|config, _, notifier| {
        notifier.supported.store(true, Ordering::SeqCst);
        *notifier.action.lock().unwrap() = Some("retry".to_string());
        config
    });
    let take = make_take(&running.paths.recordings_dir, SystemTime::now());
    running.state.set_failure("stream failed", Some(&take));
    // Start succeeds, then the pump fails.
    *running.state.start_error.lock().unwrap() = None;
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    *running.state.pump_error.lock().unwrap() = Some("stream failed".to_string());
    wait_until("pump failure notification", || {
        running.notifier.requests().len() == 1
    });
    let request = &running.notifier.requests()[0];
    assert!(request.body.contains("stream failed"));
    assert!(!request.body.contains("fixture-secret-key"));
    assert!(!request.body.contains("kurtarılan"));
    std::thread::sleep(Duration::from_millis(450));
    assert_eq!(
        running.notifier.requests().len(),
        1,
        "one notification per failed take"
    );
    // The Retry action of the notification is routed through the running
    // controller: fake session default NoTake, still one action only.
    wait_until("retry request settles", || {
        running.state.retry_calls.load(Ordering::SeqCst) >= 1
    });
    assert_eq!(running.state.retry_calls.load(Ordering::SeqCst), 1);
}
