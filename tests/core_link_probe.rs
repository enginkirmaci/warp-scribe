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

use std::collections::BTreeMap;
use warp_scribe::core_host::{CoreBackend, CoreCommand, CoreUpdate, HostRequest};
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

#[test]
fn core_link_exposes_live_settings_updates_and_retry_media_commands() {
    let home = tempfile::tempdir().expect("scratch home");
    let env = scratch_env(home.path());
    let prepared = control::prepare(&env, false).expect("the core prepares");
    let paths = prepared.paths.clone();
    let handle = control::start_prepared(FakeSession::new(), prepared, None, LiveStatus::default())
        .expect("the core starts");
    let link = CoreLink::new(Arc::new(handle));
    let client = DoorClient::from_paths(&paths).expect("published endpoint");

    // A settings change from the CLI/door lands as SettingsUpdated and
    // refreshes the adapter's cached snapshot for the host.
    let mut change = BTreeMap::new();
    change.insert("reduce_motion".to_string(), "true".to_string());
    let response = client.settings_set(change).expect("settings_set answers");
    assert!(
        response.ok,
        "reduce_motion is a valid setting: {response:?}"
    );
    let mut updates = Vec::new();
    assert!(
        wait_until(
            || {
                updates.extend(link.take_updates());
                updates.iter().any(|update| {
                    matches!(
                        update,
                        CoreUpdate::SettingsUpdated(snapshot) if snapshot.settings.reduce_motion
                    )
                })
            },
            Duration::from_secs(3)
        ),
        "the door settings change reaches the host adapter"
    );
    assert!(
        link.settings_snapshot()
            .is_some_and(|snapshot| snapshot.settings.reduce_motion),
        "the cached settings reflect the door change"
    );

    // A UI-originated write goes through the same door off the foreground
    // thread and returns the refreshed SettingsSnapshot.
    let mut ui_change = BTreeMap::new();
    ui_change.insert("close_to_tray".to_string(), "false".to_string());
    link.set_settings(ui_change);
    let mut applied = None;
    assert!(
        wait_until(
            || {
                for update in link.take_updates() {
                    if let CoreUpdate::SettingsApplied(result) = update
                        && result.ok
                        && result
                            .snapshot
                            .as_ref()
                            .is_some_and(|snapshot| !snapshot.settings.close_to_tray)
                    {
                        applied = Some(result);
                    }
                }
                applied.is_some()
            },
            Duration::from_secs(3)
        ),
        "the UI settings write returns SettingsApplied with the snapshot"
    );
    assert!(applied.unwrap().error.is_none());

    // Rejected values return the core's error and leave the cache untouched.
    let mut bad = BTreeMap::new();
    bad.insert("close_to_tray".to_string(), "maybe".to_string());
    link.set_settings(bad);
    let mut rejection = None;
    assert!(
        wait_until(
            || {
                for update in link.take_updates() {
                    if let CoreUpdate::SettingsApplied(result) = update
                        && !result.ok
                    {
                        rejection = Some(result);
                    }
                }
                rejection.is_some()
            },
            Duration::from_secs(3)
        ),
        "the invalid setting is rejected with an error"
    );
    let rejection = rejection.unwrap();
    assert!(rejection.error.is_some());
    assert!(
        link.settings_snapshot()
            .is_some_and(|snapshot| !snapshot.settings.close_to_tray),
        "a rejected write leaves the cached running settings unchanged"
    );

    // T26/T27 commands are accepted by the controller queue through the
    // adapter; the scripted session makes them quiet no-ops.
    assert!(CoreBackend::retry_last(&link));
    assert!(CoreBackend::resume_media(&link));
    link.command(CoreCommand::RetryLast);
    link.command(CoreCommand::MediaResume);
    assert!(client.status().expect("status still answers").ok);

    let _ = client.quit();
    assert!(
        wait_until(
            || !paths.ipc_port_file.exists() && !paths.ipc_token_file.exists(),
            Duration::from_secs(3)
        ),
        "quit unpublishes the endpoint"
    );
    link.shutdown();
    assert!(link.handle().is_finished());
}

#[test]
fn core_link_window_box_goes_through_the_door_and_refreshes_the_snapshot() {
    use warp_scribe_core::settings::WindowBox;

    let home = tempfile::tempdir().expect("scratch home");
    let env = scratch_env(home.path());
    let paths = warp_scribe_core::paths::Paths::discover(&env).expect("scratch paths");
    std::fs::create_dir_all(&paths.config_dir).expect("config dir");
    std::fs::write(
        &paths.settings_file,
        r#"{"schema_version":1,"future_knob":true,"reduce_motion":false}"#,
    )
    .expect("seed settings with an unknown key");
    let prepared = control::prepare(&env, false).expect("the core prepares");
    let handle = control::start_prepared(FakeSession::new(), prepared, None, LiveStatus::default())
        .expect("the core starts");
    let link = CoreLink::new(Arc::new(handle));
    let client = DoorClient::from_paths(&paths).expect("published endpoint");

    let first = WindowBox {
        x: 40,
        y: 50,
        w: 900,
        h: 700,
    };
    let snapshot = CoreBackend::set_window_box(&link, Some(first)).expect("window box saved");
    assert_eq!(snapshot.settings.window_box, Some(first));
    assert_eq!(
        CoreBackend::settings_snapshot(&link)
            .expect("cached snapshot")
            .settings
            .window_box,
        Some(first)
    );
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&paths.settings_file).unwrap()).unwrap();
    assert_eq!(
        raw["future_knob"], true,
        "unknown keys survive the core write"
    );
    assert_eq!(raw["window_box"]["w"], 900);

    // A CLI settings change arrives before the next window-box save: the
    // returned snapshot must carry it, not a stale cached copy.
    let mut change = BTreeMap::new();
    change.insert("reduce_motion".to_string(), "true".to_string());
    assert!(
        client
            .settings_set(change)
            .expect("settings_set answers")
            .ok
    );
    let second = WindowBox {
        x: 11,
        y: 22,
        w: 800,
        h: 600,
    };
    let snapshot =
        CoreBackend::set_window_box(&link, Some(second)).expect("second window box saved");
    assert_eq!(snapshot.settings.window_box, Some(second));
    assert!(
        snapshot.settings.reduce_motion,
        "the returned snapshot includes the CLI change"
    );
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&paths.settings_file).unwrap()).unwrap();
    assert_eq!(raw["future_knob"], true);
    assert_eq!(raw["reduce_motion"], true);
    assert_eq!(raw["window_box"]["w"], 800);

    // Clearing the box (None) drops it and leaves the other settings alone.
    let snapshot = CoreBackend::set_window_box(&link, None).expect("window box cleared");
    assert_eq!(snapshot.settings.window_box, None);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&paths.settings_file).unwrap()).unwrap();
    assert!(raw["window_box"].is_null(), "cleared window_box: {raw}");
    assert_eq!(raw["future_knob"], true);
    assert_eq!(raw["reduce_motion"], true);

    let _ = client.quit();
    assert!(
        wait_until(
            || !paths.ipc_port_file.exists() && !paths.ipc_token_file.exists(),
            Duration::from_secs(3)
        ),
        "quit unpublishes the endpoint"
    );
    link.shutdown();
}

#[test]
fn core_link_serializes_rapid_settings_writes_in_call_order() {
    let home = tempfile::tempdir().expect("scratch home");
    let env = scratch_env(home.path());
    let prepared = control::prepare(&env, false).expect("the core prepares");
    let paths = prepared.paths.clone();
    let handle = control::start_prepared(FakeSession::new(), prepared, None, LiveStatus::default())
        .expect("the core starts");
    let link = CoreLink::new(Arc::new(handle));

    let mut first = BTreeMap::new();
    first.insert("reduce_motion".to_string(), "true".to_string());
    let mut second = BTreeMap::new();
    second.insert("close_to_tray".to_string(), "false".to_string());
    link.set_settings(first);
    link.set_settings(second);

    let mut applied = Vec::new();
    assert!(
        wait_until(
            || {
                for update in link.take_updates() {
                    if let CoreUpdate::SettingsApplied(result) = update
                        && result.ok
                        && result.snapshot.is_some()
                    {
                        applied.push(result.snapshot.unwrap());
                    }
                }
                applied.len() == 2
            },
            Duration::from_secs(3)
        ),
        "both rapid settings writes return applied snapshots"
    );
    assert!(applied[0].settings.reduce_motion);
    assert!(
        applied[0].settings.close_to_tray,
        "the first queued write is applied before the second"
    );
    assert!(applied[1].settings.reduce_motion);
    assert!(!applied[1].settings.close_to_tray);
    let cached = link.settings_snapshot().expect("cached snapshot");
    assert!(cached.settings.reduce_motion);
    assert!(!cached.settings.close_to_tray);

    let _ = DoorClient::from_paths(&paths)
        .expect("published endpoint")
        .quit();
    assert!(
        wait_until(
            || !paths.ipc_port_file.exists() && !paths.ipc_token_file.exists(),
            Duration::from_secs(3)
        ),
        "quit unpublishes the endpoint"
    );
    link.shutdown();
}
