//! Integration probe for the app's T19 core link: a real core controller,
//! loopback door, endpoint publication and instance lock around a scripted
//! `SessionControl`, driven through the app's `CoreBackend` adapter.
//!
//! No microphone, API key, network or compositor is touched: the session is a
//! small scripted state machine whose only job is to let the controller and
//! door move phases and exercise start/stop/quit.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use warp_scribe::core_host::{CoreBackend, CoreCommand, HostRequest};
use warp_scribe::core_link::CoreLink;
use warp_scribe_core::control::{self, ControlError, LiveStatus};
use warp_scribe_core::door::{self, DoorClient};
use warp_scribe_core::inject::DictationVerb;
use warp_scribe_core::paths::Env;
use warp_scribe_core::session::{Phase, Pump, SessionControl, SessionError, Snapshot};

#[derive(Default)]
struct FakeState {
    phase: Option<Phase>,
    starts: usize,
    stops: usize,
}

#[derive(Clone)]
struct FakeSession {
    state: Arc<Mutex<FakeState>>,
}

impl FakeSession {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                phase: Some(Phase::Idle),
                ..Default::default()
            })),
        }
    }

    fn starts(&self) -> usize {
        self.state.lock().unwrap().starts
    }

    fn stops(&self) -> usize {
        self.state.lock().unwrap().stops
    }

    fn phase_now(&self) -> Phase {
        self.state.lock().unwrap().phase.unwrap_or(Phase::Idle)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase_now(),
            elapsed: Duration::ZERO,
            phase_elapsed: Duration::ZERO,
            model: "scribe_v3_live".into(),
            last_error: None,
            last_transcript: None,
            spool: None,
        }
    }
}

impl SessionControl for FakeSession {
    async fn start(&mut self, _verb: DictationVerb) -> Result<(), SessionError> {
        let mut state = self.state.lock().unwrap();
        state.starts += 1;
        state.phase = Some(Phase::Recording);
        Ok(())
    }

    async fn pump(&mut self) -> Result<Pump, SessionError> {
        // Let the controller's select loop breathe instead of spinning while
        // the scripted session is "recording".
        tokio::time::sleep(Duration::from_millis(25)).await;
        Ok(Pump::Continue)
    }

    async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        let mut state = self.state.lock().unwrap();
        if state.phase.is_some_and(|phase| phase != Phase::Idle) {
            state.stops += 1;
        }
        state.phase = Some(Phase::Idle);
        drop(state);
        Ok(self.snapshot())
    }

    async fn update_keyterms(&mut self, _keyterms: &[String]) -> Result<(), SessionError> {
        Ok(())
    }

    async fn cancel(&mut self) {
        self.state.lock().unwrap().phase = Some(Phase::Idle);
    }

    async fn abort_connecting(&mut self) {
        self.state.lock().unwrap().phase = Some(Phase::Idle);
    }

    fn status(&self) -> Snapshot {
        self.snapshot()
    }

    fn phase(&self) -> Phase {
        self.phase_now()
    }
}

fn wait_until(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn scratch_env(home: &std::path::Path) -> Env {
    Env::new([("HOME", home.to_string_lossy().into_owned())])
}

fn endpoint_files(paths: &warp_scribe_core::paths::Paths) -> (PathBuf, PathBuf) {
    (paths.ipc_port_file.clone(), paths.ipc_token_file.clone())
}

#[test]
fn core_link_starts_serves_forwards_quits_and_cleans_up() {
    let home = tempfile::tempdir().expect("scratch home");
    let env = scratch_env(home.path());

    // prepare() takes the instance lock first, then runs the one-time importer
    // and loads settings/history; start_prepared() reuses the carried lock.
    let prepared = control::prepare(&env, false).expect("the core prepares");
    let paths = prepared.paths.clone();
    let fake = FakeSession::new();
    let handle = control::start_prepared(fake.clone(), prepared, None, LiveStatus::default())
        .expect("the core starts and publishes its door");
    let link = CoreLink::new(Arc::new(handle));

    // Endpoint files are published privately.
    let (port_file, token_file) = endpoint_files(&paths);
    assert!(port_file.is_file(), "ipc.port is published");
    assert!(token_file.is_file(), "ipc.token is published");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [&port_file, &token_file] {
            let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} is private", file.display());
        }
    }

    // The adapter's snapshot mirrors the core status cache.
    assert_eq!(link.snapshot().phase, Phase::Idle);

    // A non-blocking Start command reaches the scripted session and the
    // snapshot the host polls moves to recording.
    link.command(CoreCommand::Start);
    assert!(
        wait_until(
            || link.snapshot().phase == Phase::Recording,
            Duration::from_secs(3)
        ),
        "start moves the core phase to recording"
    );
    assert_eq!(fake.starts(), 1);

    // The real door answers status and a second launch's forwarding helpers
    // both reach the running instance.
    let client = DoorClient::from_paths(&paths).expect("a published endpoint opens a client");
    let status = client.status().expect("status answers");
    assert!(status.ok);
    assert_eq!(
        status.status.as_ref().map(|snapshot| snapshot.phase()),
        Some(Phase::Recording)
    );
    assert!(door::forward_ping(&paths.config_dir));
    assert!(door::forward_open(&paths.config_dir));
    let mut requests = Vec::new();
    assert!(
        wait_until(
            || {
                requests.extend(link.take_host_requests());
                requests.contains(&HostRequest::Open)
            },
            Duration::from_secs(3)
        ),
        "the door-relayed open reaches the host adapter"
    );

    // Stop queues through the controller and lands back in idle.
    link.command(CoreCommand::Stop);
    assert!(
        wait_until(
            || link.snapshot().phase == Phase::Idle,
            Duration::from_secs(3)
        ),
        "stop moves the core phase back to idle"
    );
    assert!(fake.stops() >= 1);

    // While the first core holds the lock, a second lock-first prepare is
    // refused before it can import or load settings/history, and the live
    // endpoint is untouched.
    let second = control::prepare(&env, false);
    match second {
        Err(ControlError::AlreadyRunning) => {}
        Err(other) => panic!("expected AlreadyRunning, got {other:?}"),
        Ok(_) => panic!("a second prepare must not take the lock while it is held"),
    }
    assert!(port_file.is_file());
    assert!(token_file.is_file());
    // The lock-first path did not create an import report or new settings.
    assert!(!paths.import_report_file.exists());
    assert!(!paths.settings_file.exists());

    // The door's quit stops the session, unpublishes the endpoint and releases
    // the lock before replying; the host adapter sees the quit request.
    let quit = client.quit().expect("quit answers");
    assert!(quit.ok);
    assert!(!port_file.exists(), "quit unpublishes ipc.port");
    assert!(!token_file.exists(), "quit unpublishes ipc.token");
    let mut requests_after_quit = Vec::new();
    assert!(
        wait_until(
            || {
                requests_after_quit.extend(link.take_host_requests());
                requests_after_quit.contains(&HostRequest::Quit)
            },
            Duration::from_secs(3)
        ),
        "quit reaches the host adapter"
    );

    // The explicit-quit shutdown call is idempotent and joins the core thread.
    link.shutdown();
    assert!(link.handle().is_finished(), "the core thread ended");
    assert!(!port_file.exists());
    assert!(!token_file.exists());
    assert!(!door::forward_open(&paths.config_dir));
    assert!(!door::forward_ping(&paths.config_dir));

    // The lock was released with the core: a fresh core can start again.
    let prepared_three = control::prepare(&env, false).expect("third prepare");
    let third = control::start_prepared(
        FakeSession::new(),
        prepared_three,
        None,
        LiveStatus::default(),
    )
    .expect("the lock is free after the explicit quit");
    third.shutdown();
    assert!(!port_file.exists());
    assert!(!token_file.exists());
}
