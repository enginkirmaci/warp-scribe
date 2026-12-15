//! T19: core controller, loopback door, first-use import and instance lock.
//! All tests use scratch HOME/XDG trees and a scripted fake session; no live
//! audio, API, fcitx5, compositor or session bus is touched.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use warp_scribe_core::control::{self, ControlConfig, ControlError};
use warp_scribe_core::door::{
    self, Command, DoorClient, DoorError, HostEvent, HostRequest, LiveStatus, MAX_CONNECTIONS,
    MAX_REQUEST_LINE,
};
use warp_scribe_core::instance::InstanceLock;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::session::{Phase, Pump, SessionControl, SessionError, Snapshot};
use warp_scribe_core::settings;

fn scratch() -> (tempfile::TempDir, Env, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new([("HOME", dir.path().to_string_lossy().into_owned())]);
    let paths = Paths::for_home(dir.path());
    (dir, env, paths)
}

#[derive(Clone)]
struct FakeState {
    phase: Arc<Mutex<Phase>>,
    snapshot: Arc<Mutex<Snapshot>>,
    calls: Arc<Mutex<Vec<String>>>,
    applied_settings: Arc<Mutex<Vec<settings::Settings>>>,
    start_delay_ms: Arc<AtomicU64>,
    fail_keyterms: Arc<AtomicBool>,
}

impl FakeState {
    fn new() -> Self {
        Self::with_snapshot(Snapshot {
            phase: Phase::Idle,
            elapsed: Duration::ZERO,
            phase_elapsed: Duration::ZERO,
            model: "scribe_v3_live".to_string(),
            last_error: None,
            last_transcript: None,
            spool: None,
        })
    }

    fn with_snapshot(snapshot: Snapshot) -> Self {
        let phase = snapshot.phase;
        Self {
            phase: Arc::new(Mutex::new(phase)),
            snapshot: Arc::new(Mutex::new(snapshot)),
            calls: Arc::new(Mutex::new(Vec::new())),
            applied_settings: Arc::new(Mutex::new(Vec::new())),
            start_delay_ms: Arc::new(AtomicU64::new(0)),
            fail_keyterms: Arc::new(AtomicBool::new(false)),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn applied_settings(&self) -> Vec<settings::Settings> {
        self.applied_settings.lock().unwrap().clone()
    }

    fn phase(&self) -> Phase {
        *self.phase.lock().unwrap()
    }

    fn set_start_delay_ms(&self, ms: u64) {
        self.start_delay_ms.store(ms, Ordering::SeqCst);
    }

    fn set_fail_keyterms(&self, fail: bool) {
        self.fail_keyterms.store(fail, Ordering::SeqCst);
    }
}

struct FakeSession {
    state: FakeState,
}

impl SessionControl for FakeSession {
    async fn start(
        &mut self,
        verb: warp_scribe_core::inject::DictationVerb,
    ) -> Result<(), SessionError> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("start:{verb:?}"));
        let delay = self.state.start_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let mut phase = self.state.phase.lock().unwrap();
        if *phase == Phase::Finalising {
            return Err(SessionError::Busy);
        }
        *phase = Phase::Recording;
        let mut snapshot = self.state.snapshot.lock().unwrap();
        snapshot.phase = Phase::Recording;
        snapshot.last_error = None;
        Ok(())
    }

    async fn pump(&mut self) -> Result<Pump, SessionError> {
        if self.state.phase() == Phase::Recording {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok(Pump::Continue)
        } else {
            Ok(Pump::Finished)
        }
    }

    async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        self.state.calls.lock().unwrap().push("stop".to_string());
        *self.state.phase.lock().unwrap() = Phase::Idle;
        let mut snapshot = self.state.snapshot.lock().unwrap();
        snapshot.phase = Phase::Idle;
        snapshot.spool = None;
        Ok(snapshot.clone())
    }

    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), SessionError> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("keyterms:{}", keyterms.join(",")));
        if self.state.fail_keyterms.load(Ordering::SeqCst) {
            return Err(SessionError::Closed);
        }
        Ok(())
    }

    async fn cancel(&mut self) {
        self.state.calls.lock().unwrap().push("cancel".to_string());
        *self.state.phase.lock().unwrap() = Phase::Idle;
    }

    async fn abort_connecting(&mut self) {
        self.state.calls.lock().unwrap().push("abort".to_string());
        *self.state.phase.lock().unwrap() = Phase::Idle;
    }

    fn status(&self) -> Snapshot {
        self.state.snapshot.lock().unwrap().clone()
    }

    fn phase(&self) -> Phase {
        self.state.phase()
    }

    fn apply_settings(&mut self, settings: &warp_scribe_core::settings::Settings) {
        self.state
            .applied_settings
            .lock()
            .unwrap()
            .push(settings.clone());
        // Mirror the production SessionConfig: the snapshot model follows the
        // applied settings immediately.
        self.state.snapshot.lock().unwrap().model = settings.model.clone();
    }
}

struct Running {
    // Drop order: the core is shut down before the scratch directory goes.
    handle: control::CoreHandle,
    paths: Paths,
    state: FakeState,
    host: Option<Receiver<HostEvent>>,
    _dir: tempfile::TempDir,
}

fn start(state: FakeState) -> Running {
    let (dir, env, paths) = scratch();
    let (tx, rx) = std::sync::mpsc::channel();
    let config = ControlConfig::new(env).with_host_events(tx);
    let handle = control::start(
        FakeSession {
            state: state.clone(),
        },
        config,
    )
    .unwrap();
    Running {
        handle,
        paths,
        state,
        host: Some(rx),
        _dir: dir,
    }
}

fn start_with_live(state: FakeState, live: LiveStatus) -> Running {
    let (dir, env, paths) = scratch();
    let (tx, rx) = std::sync::mpsc::channel();
    let config = ControlConfig::new(env).with_host_events(tx).with_live(live);
    let handle = control::start(
        FakeSession {
            state: state.clone(),
        },
        config,
    )
    .unwrap();
    Running {
        handle,
        paths,
        state,
        host: Some(rx),
        _dir: dir,
    }
}

fn client(running: &Running) -> DoorClient {
    DoorClient::from_paths(&running.paths).unwrap()
}

fn wait_for<F: Fn() -> bool>(what: &str, predicate: F) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn wait_for_event<F: Fn(&HostEvent) -> bool>(rx: &Receiver<HostEvent>, predicate: F) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => {
                if predicate(&event) {
                    return true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
    false
}

fn raw_request(port: u16, line: &str) -> serde_json::Value {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response).unwrap();
    serde_json::from_str(&response).unwrap()
}

fn valid_raw(port: u16, token: &str, command: &str) -> serde_json::Value {
    raw_request(
        port,
        &json!({
            "version": door::PROTOCOL_VERSION,
            "app": door::APP_IDENTITY,
            "token": token,
            "command": command,
        })
        .to_string(),
    )
}

#[test]
fn core_handle_is_send_sync_and_static_for_the_host_adapter() {
    fn assert_traits<T: Send + Sync + 'static>() {}
    assert_traits::<control::CoreHandle>();
    assert_traits::<ControlConfig>();
    assert_traits::<HostEvent>();
}

// ---------------------------------------------------------------------------
// Door endpoint, auth and protocol
// ---------------------------------------------------------------------------

#[test]
fn ping_status_and_private_endpoint_files() {
    let running = start(FakeState::new());
    let endpoint = door::endpoint_in(&running.paths.config_dir).expect("endpoint published");
    assert_eq!(endpoint.port, running.handle.port());
    assert_eq!(endpoint.token.len(), 64);
    assert!(endpoint.token.chars().all(|ch| ch.is_ascii_hexdigit()));

    for file in [
        running.paths.config_dir.join("ipc.port"),
        running.paths.config_dir.join("ipc.token"),
        running.paths.config_dir.join("instance.lock"),
    ] {
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600,
            "{}",
            file.display()
        );
    }
    assert_eq!(
        fs::metadata(&running.paths.config_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let client = client(&running);
    let pong = client.ping().unwrap();
    assert!(pong.ok);
    assert_eq!(pong.pong, Some(true));
    assert_eq!(pong.version, door::PROTOCOL_VERSION);
    assert_eq!(pong.app, door::APP_IDENTITY);

    let status = client.status().unwrap();
    assert!(status.ok);
    let snapshot = status.status.unwrap();
    assert_eq!(snapshot.phase, "idle");
    assert_eq!(snapshot.phase(), Phase::Idle);
    assert_eq!(snapshot.model, "scribe_v3_live");
    assert_eq!(snapshot.spool, None);

    assert!(
        running
            .handle
            .drain_host_events()
            .iter()
            .any(|event| matches!(event, HostEvent::Status(_))),
        "startup publishes an initial status event"
    );
    running.handle.shutdown();
    assert!(!running.paths.config_dir.join("ipc.port").exists());
    assert!(!running.paths.config_dir.join("ipc.token").exists());
    assert!(matches!(
        DoorClient::from_paths(&running.paths),
        Err(DoorError::NotRunning)
    ));
    assert!(matches!(
        client.status(),
        Err(DoorError::NotRunning | DoorError::Connect(_) | DoorError::Protocol(_))
    ));
}

#[test]
fn live_status_is_injected_into_the_status_snapshot() {
    let live = LiveStatus {
        addon_loaded: true,
        probe_ok: false,
        fallback_reason: Some("focus_lost".to_string()),
    };
    let running = start_with_live(FakeState::new(), live.clone());
    let status = client(&running).status().unwrap().status.unwrap();
    assert_eq!(status.live, live);
    running.handle.set_live(LiveStatus::default());
    assert_eq!(
        client(&running).status().unwrap().status.unwrap().live,
        LiveStatus::default()
    );
}

#[test]
fn the_door_refuses_bad_auth_version_app_command_and_junk_without_dying() {
    let running = start(FakeState::new());
    let endpoint = door::endpoint_in(&running.paths.config_dir).unwrap();
    let port = endpoint.port;
    let token = endpoint.token;

    let wrong = raw_request(
        port,
        &json!({
            "version": 1,
            "app": "warp-scribe",
            "token": "wrong-token",
            "command": "ping",
        })
        .to_string(),
    );
    assert_eq!(wrong["ok"], false);
    assert_eq!(wrong["error"], "unauthorized");
    assert!(client(&running).ping().unwrap().ok);

    let bad_version = raw_request(
        port,
        &json!({
            "version": 99,
            "app": "warp-scribe",
            "token": token,
            "command": "ping",
        })
        .to_string(),
    );
    assert_eq!(bad_version["ok"], false);
    assert!(
        bad_version["error"]
            .as_str()
            .unwrap()
            .contains("unsupported protocol version 99"),
        "{bad_version}"
    );
    assert!(client(&running).ping().unwrap().ok);

    let bad_app = raw_request(
        port,
        &json!({
            "version": 1,
            "app": "some-other-app",
            "token": token,
            "command": "ping",
        })
        .to_string(),
    );
    assert_eq!(bad_app["ok"], false);
    assert!(
        bad_app["error"]
            .as_str()
            .unwrap()
            .contains("unexpected app identity"),
        "{bad_app}"
    );
    assert!(client(&running).ping().unwrap().ok);

    let bad_command = valid_raw(port, &token, "explode");
    assert_eq!(bad_command["ok"], false);
    assert!(
        bad_command["error"]
            .as_str()
            .unwrap()
            .contains("unknown command `explode`"),
        "{bad_command}"
    );
    assert!(client(&running).ping().unwrap().ok);

    let junk = raw_request(port, "not json at all");
    assert_eq!(junk["ok"], false);
    assert!(junk["error"].as_str().unwrap().contains("not JSON"));
    assert!(client(&running).ping().unwrap().ok);

    // A request line over the cap is refused and the door keeps serving.
    let long = "x".repeat(MAX_REQUEST_LINE + 100);
    let too_long = raw_request(port, &long);
    assert_eq!(too_long["ok"], false);
    assert!(
        too_long["error"]
            .as_str()
            .unwrap()
            .contains("request line too long"),
        "{too_long}"
    );
    assert!(client(&running).ping().unwrap().ok);
}

#[test]
fn malformed_settings_payload_is_refused_without_taking_the_door_down() {
    let running = start(FakeState::new());
    let endpoint = door::endpoint_in(&running.paths.config_dir).unwrap();
    let response = raw_request(
        endpoint.port,
        &json!({
            "version": 1,
            "app": "warp-scribe",
            "token": endpoint.token,
            "command": "settings_set",
            "settings": {"tones": 3},
        })
        .to_string(),
    );
    assert_eq!(response["ok"], false);
    assert!(response["error"].as_str().unwrap().contains("strings"));
    assert!(client(&running).ping().unwrap().ok);

    let missing = raw_request(
        endpoint.port,
        &json!({
            "version": 1,
            "app": "warp-scribe",
            "token": endpoint.token,
            "command": "settings_set",
        })
        .to_string(),
    );
    assert_eq!(missing["ok"], false);
    assert!(client(&running).ping().unwrap().ok);
}

// ---------------------------------------------------------------------------
// Commands, snapshots and settings
// ---------------------------------------------------------------------------

#[test]
fn session_commands_are_forwarded_through_the_door() {
    let running = start(FakeState::new());
    let client = client(&running);

    let started = client.start().unwrap();
    assert!(started.ok);
    assert_eq!(started.status.unwrap().phase, "recording");
    assert_eq!(running.state.calls(), vec!["start:Start".to_string()]);
    assert_eq!(running.state.phase(), Phase::Recording);

    let toggled = client.toggle().unwrap();
    assert!(toggled.ok);
    assert_eq!(toggled.status.unwrap().phase, "idle");
    assert_eq!(
        running.state.calls(),
        vec!["start:Start".to_string(), "stop".to_string()]
    );

    let toggled = client.toggle().unwrap();
    assert!(toggled.ok);
    assert_eq!(toggled.status.unwrap().phase, "recording");
    assert_eq!(
        running.state.calls(),
        vec![
            "start:Start".to_string(),
            "stop".to_string(),
            "start:Toggle".to_string()
        ]
    );

    let stopped = client.stop().unwrap();
    assert!(stopped.ok);
    assert_eq!(stopped.status.unwrap().phase, "idle");
    assert_eq!(
        running.state.calls(),
        vec![
            "start:Start".to_string(),
            "stop".to_string(),
            "start:Toggle".to_string(),
            "stop".to_string()
        ]
    );
}

#[test]
fn status_snapshot_carries_the_old_contract_fields() {
    let state = FakeState::with_snapshot(Snapshot {
        phase: Phase::Idle,
        elapsed: Duration::from_millis(1234),
        phase_elapsed: Duration::from_millis(234),
        model: "scribe_v3_live".to_string(),
        last_error: None,
        last_transcript: Some("merhaba".to_string()),
        spool: Some(PathBuf::from("/tmp/take.wav")),
    });
    let live = LiveStatus {
        addon_loaded: true,
        probe_ok: true,
        fallback_reason: None,
    };
    let running = start_with_live(state, live.clone());
    let status = client(&running).status().unwrap().status.unwrap();
    assert_eq!(status.phase, "idle");
    assert_eq!(status.elapsed_ms, 1234);
    assert_eq!(status.phase_elapsed_ms, 234);
    assert_eq!(status.model, "scribe_v3_live");
    assert_eq!(status.last_transcript.as_deref(), Some("merhaba"));
    assert_eq!(status.spool.as_deref(), Some("/tmp/take.wav"));
    assert_eq!(status.live, live);
    let json = serde_json::to_string(&status).unwrap();
    assert!(json.contains("\"phase\":\"idle\""));
    assert!(json.contains("\"elapsed_ms\":1234"));
}

#[test]
fn open_relays_to_the_host_and_quit_cleans_up_before_the_reply() {
    let mut running = start(FakeState::new());
    let host = running.host.take().unwrap();
    let client = client(&running);

    let open = client.open().unwrap();
    assert!(open.ok);
    assert!(
        wait_for_event(&host, |event| matches!(event, HostEvent::Open)),
        "host must receive the relayed open"
    );
    assert_eq!(running.handle.take_host_requests(), vec![HostRequest::Open]);
    assert!(
        running.state.calls().is_empty(),
        "open must not start a take"
    );

    let started = client.start().unwrap();
    assert!(started.ok);
    let quit = client.quit().unwrap();
    assert!(quit.ok, "{quit:?}");
    assert_eq!(quit.status.unwrap().phase, "idle");
    assert_eq!(
        running
            .state
            .calls()
            .iter()
            .filter(|call| call.as_str() == "stop")
            .count(),
        1,
        "quit stops capture exactly once"
    );
    // Visible to the client immediately after the reply.
    assert!(!running.paths.config_dir.join("ipc.port").exists());
    assert!(!running.paths.config_dir.join("ipc.token").exists());
    // The lock is released; a new core can take it.
    let handle = running.handle;
    let paths = running.paths.clone();
    let state = running.state.clone();
    let dir = running._dir;
    wait_for("core thread after quit", || handle.is_finished());
    assert!(
        wait_for_event(&host, |event| matches!(event, HostEvent::Quit)),
        "host must be told to exit after quit"
    );
    let env = Env::new([("HOME", dir.path().to_string_lossy().into_owned())]);
    let (tx, _rx) = std::sync::mpsc::channel();
    let second = control::start(
        FakeSession { state },
        ControlConfig::new(env).with_host_events(tx),
    )
    .expect("the lock is released after quit");
    assert!(DoorClient::from_paths(&paths).unwrap().ping().unwrap().ok);
    second.shutdown();
    drop(dir);
}

#[test]
fn host_shutdown_stops_the_session_and_removes_the_endpoint() {
    let running = start(FakeState::new());
    let client = client(&running);
    assert!(client.start().unwrap().ok);
    assert!(running.handle.toggle());
    wait_for("toggle to stop the take", || {
        running.state.phase() == Phase::Idle
    });
    running.handle.shutdown();
    assert!(
        running
            .state
            .calls()
            .iter()
            .filter(|call| call.as_str() == "stop")
            .count()
            >= 2
    );
    assert!(!running.paths.config_dir.join("ipc.port").exists());
    assert!(!running.paths.config_dir.join("ipc.token").exists());
    assert!(running.handle.is_finished());
}

#[test]
fn host_commands_are_nonblocking_and_deliver_to_the_session() {
    let running = start(FakeState::new());
    assert!(running.handle.start());
    wait_for("session start", || {
        running.state.phase() == Phase::Recording
    });
    assert!(running.handle.toggle());
    wait_for("session stop", || running.state.phase() == Phase::Idle);
    assert!(running.handle.stop());
    wait_for("stop call", || {
        running
            .state
            .calls()
            .iter()
            .filter(|call| call.as_str() == "stop")
            .count()
            >= 2
    });
    assert!(!running.handle.enqueue(Command::Ping));
    assert!(!running.handle.enqueue(Command::Open));
    assert_eq!(running.state.calls()[0], "start:Start".to_string());
}

#[test]
fn ping_and_status_stay_responsive_while_start_is_connecting() {
    let running = start(FakeState::new());
    running.state.set_start_delay_ms(300);
    let client = client(&running);
    let starter = client.clone();
    let start_thread = std::thread::spawn(move || starter.start());

    std::thread::sleep(Duration::from_millis(60));
    let started = Instant::now();
    assert!(client.ping().unwrap().ok);
    let status = client.status().unwrap();
    assert!(status.ok);
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "ping/status must stay responsive while start is connecting: {:?}",
        started.elapsed()
    );
    let started_response = start_thread.join().unwrap().unwrap();
    assert!(started_response.ok);
    assert_eq!(started_response.status.unwrap().phase, "recording");
}

#[test]
fn settings_get_set_validate_apply_and_refuse_mid_take_changes() {
    let running = start(FakeState::new());
    let client = client(&running);

    let get = client.settings_get().unwrap();
    assert!(get.ok);
    let snapshot = get.settings.clone().unwrap();
    assert_eq!(snapshot.settings.model, "scribe_v3_live");
    assert_eq!(snapshot.settings.show_popup, true);
    assert!(!snapshot.key_present);
    assert_eq!(
        snapshot.path,
        running.paths.settings_file.display().to_string()
    );
    let get_json = serde_json::to_string(&get).unwrap();
    assert!(!get_json.contains("api-key"));
    assert!(!get_json.contains("sk_"));

    let mut changes = BTreeMap::new();
    changes.insert("model".to_string(), "scribe_v2_realtime".to_string());
    changes.insert("show_popup".to_string(), "false".to_string());
    changes.insert("keyterms".to_string(), "Warp, Scribe".to_string());
    changes.insert("history".to_string(), "false".to_string());
    let set = client.settings_set(changes).unwrap();
    assert!(set.ok, "{set:?}");
    let updated = set.settings.unwrap();
    assert_eq!(updated.settings.model, "scribe_v2_realtime");
    assert!(!updated.settings.show_popup);
    assert_eq!(updated.settings.keyterms, vec!["Warp", "Scribe"]);
    assert!(set.note.as_deref().unwrap().contains("applied"));
    assert_eq!(
        running.state.applied_settings().len(),
        1,
        "an idle settings_set pushes the new document into the session"
    );
    assert_eq!(
        client.status().unwrap().status.unwrap().model,
        "scribe_v2_realtime"
    );
    let disk = settings::Settings::load(&running.paths.settings_file)
        .unwrap()
        .0;
    assert_eq!(disk.model, "scribe_v2_realtime");
    assert!(!disk.history);
    assert!(
        !running.handle.history().lock().unwrap().writes_enabled(),
        "history writes follow the setting"
    );
    assert!(
        running
            .handle
            .drain_host_events()
            .iter()
            .any(|event| matches!(event, HostEvent::Settings(_)))
    );

    let before = fs::read(&running.paths.settings_file).unwrap();
    let mut bad = BTreeMap::new();
    bad.insert("model".to_string(), "a bad model".to_string());
    let rejected = client.settings_set(bad).unwrap();
    assert!(!rejected.ok);
    assert!(rejected.error.as_deref().unwrap().contains("model"));
    assert_eq!(fs::read(&running.paths.settings_file).unwrap(), before);

    let mut unknown = BTreeMap::new();
    unknown.insert("osd".to_string(), "true".to_string());
    assert!(!client.settings_set(unknown).unwrap().ok);

    let empty = client.settings_set(BTreeMap::new()).unwrap();
    assert!(!empty.ok);
    assert!(empty.error.as_deref().unwrap().contains("at least one"));

    // Mid-take: only keyterms changes are accepted; other changes touch nothing.
    assert!(client.start().unwrap().ok);
    let mut mid = BTreeMap::new();
    mid.insert("tones".to_string(), "false".to_string());
    let refused = client.settings_set(mid).unwrap();
    assert!(!refused.ok);
    assert!(
        refused
            .error
            .as_deref()
            .unwrap()
            .contains("stop the current dictation")
    );
    assert_eq!(fs::read(&running.paths.settings_file).unwrap(), before);

    let mut keyterms = BTreeMap::new();
    keyterms.insert("keyterms".to_string(), "New, Terms".to_string());
    let live = client.settings_set(keyterms.clone()).unwrap();
    assert!(live.ok, "{live:?}");
    assert!(
        live.note
            .as_deref()
            .unwrap()
            .contains("applied to the running take"),
        "{:?}",
        live.note
    );
    assert_eq!(
        live.settings.unwrap().settings.keyterms,
        vec!["New", "Terms"]
    );
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "keyterms:New,Terms"),
        "{:?}",
        running.state.calls()
    );

    running.state.set_fail_keyterms(true);
    let mut third = BTreeMap::new();
    third.insert("keyterms".to_string(), "Third".to_string());
    let kept = client.settings_set(third).unwrap();
    assert!(kept.ok);
    assert!(
        kept.note.as_deref().unwrap().contains("kept its old terms"),
        "{:?}",
        kept.note
    );
    assert_eq!(
        settings::Settings::load(&running.paths.settings_file)
            .unwrap()
            .0
            .keyterms,
        vec!["Third"]
    );
    assert_eq!(
        running.state.applied_settings().len(),
        1,
        "mid-take changes never call apply_settings"
    );

    assert!(client.stop().unwrap().ok);
    let mut after = BTreeMap::new();
    after.insert("tones".to_string(), "false".to_string());
    let applied = client.settings_set(after).unwrap();
    assert!(applied.ok);
    assert!(!applied.settings.unwrap().settings.tones);
    assert_eq!(running.state.applied_settings().len(), 2);
}

#[test]
fn idle_settings_set_pushes_the_whole_document_into_the_session() {
    let running = start(FakeState::new());
    let client = client(&running);
    let mut changes = BTreeMap::new();
    for (key, value) in [
        ("model", "scribe_v2_realtime"),
        ("language", "tr"),
        ("commit", "manual"),
        ("inject", "deferred"),
        ("live_preedit", "false"),
        ("hold_live", "false"),
        ("max_session_secs", "123"),
        ("reconnect_context", "false"),
        ("history_retention_days", "7"),
        ("history_retention_entries", "50"),
        ("keyterms", "Warp, Scribe"),
        ("clipboard", "restore"),
        ("paste_settle_ms", "42"),
    ] {
        changes.insert(key.to_string(), value.to_string());
    }
    let response = client.settings_set(changes).unwrap();
    assert!(response.ok, "{response:?}");
    assert!(
        response
            .note
            .as_deref()
            .unwrap()
            .contains("saved and applied"),
        "{:?}",
        response.note
    );
    let applied = running.state.applied_settings();
    assert_eq!(applied.len(), 1);
    let settings = &applied[0];
    assert_eq!(settings.model, "scribe_v2_realtime");
    assert_eq!(settings.language, "tr");
    assert_eq!(settings.commit, "manual");
    assert_eq!(
        settings.inject,
        warp_scribe_core::settings::InjectMode::Deferred
    );
    assert!(!settings.live_preedit);
    assert!(!settings.hold_live);
    assert_eq!(settings.max_session_secs, 123);
    assert!(!settings.reconnect_context);
    assert_eq!(settings.history_retention_days, 7);
    assert_eq!(settings.history_retention_entries, 50);
    assert_eq!(settings.keyterms, vec!["Warp", "Scribe"]);
    assert_eq!(
        settings.clipboard,
        warp_scribe_core::settings::ClipboardMode::Restore
    );
    assert_eq!(settings.paste_settle_ms, 42);
    let disk = settings::Settings::load(&running.paths.settings_file)
        .unwrap()
        .0;
    assert_eq!(&disk, settings);
    assert_eq!(
        client.status().unwrap().status.unwrap().model,
        "scribe_v2_realtime"
    );
}

#[test]
fn settings_key_presence_never_exposes_the_key() {
    let (dir, _unused_env, paths) = scratch();
    let env = Env::new([
        ("HOME", dir.path().to_string_lossy().into_owned()),
        ("ELEVENLABS_API_KEY", "fixture-secret-key".to_string()),
    ]);
    let (tx, _rx) = std::sync::mpsc::channel();
    let handle = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env).with_host_events(tx),
    )
    .unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();
    let response = client.settings_get().unwrap();
    assert_eq!(response.app, "warp-scribe");
    assert!(response.settings.clone().unwrap().key_present);
    let json = serde_json::to_string(&response).unwrap();
    assert!(!json.contains("fixture-secret-key"));
    assert!(!json.contains("sk_"));
    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Import and single-instance lifecycle
// ---------------------------------------------------------------------------

#[test]
fn first_startup_imports_old_data_before_settings_load_and_second_startup_does_not() {
    let (dir, env, paths) = scratch();
    let home = dir.path();
    let old_dir = home.join(".config/omarchy-scribe");
    fs::create_dir_all(&old_dir).unwrap();
    let old_config = "model = \"scribe_v2_realtime\"\nlanguage = \"tr\"\nosd = false\nkeyterms = [\"Warp Scribe\"]\nkeep_audio = true\n";
    fs::write(old_dir.join("config.toml"), old_config).unwrap();
    fs::write(old_dir.join("api-key"), "old-fixture-key\n").unwrap();
    let old_config_before = fs::read(old_dir.join("config.toml")).unwrap();
    let old_key_before = fs::read(old_dir.join("api-key")).unwrap();

    let (tx, _rx) = std::sync::mpsc::channel();
    let handle = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env.clone()).with_host_events(tx),
    )
    .unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();
    let settings = client.settings_get().unwrap().settings.unwrap();
    assert_eq!(settings.settings.model, "scribe_v2_realtime");
    assert_eq!(settings.settings.language, "tr");
    assert!(!settings.settings.show_popup);
    assert_eq!(settings.settings.keyterms, vec!["Warp Scribe"]);
    assert!(settings.key_present);
    assert!(
        !serde_json::to_string(&settings)
            .unwrap()
            .contains("old-fixture-key")
    );
    assert!(paths.import_report_file.is_file());
    assert!(paths.key_file.is_file());
    assert_eq!(handle.import_outcome().status.as_str(), "imported");
    assert_eq!(
        fs::read(old_dir.join("config.toml")).unwrap(),
        old_config_before
    );
    assert_eq!(fs::read(old_dir.join("api-key")).unwrap(), old_key_before);

    // The old config changes after the import; a second startup must not
    // re-import it or overwrite the new settings.
    fs::write(
        old_dir.join("config.toml"),
        "model = \"scribe_v3_live\"\nlanguage = \"de\"\n",
    )
    .unwrap();
    let mut custom = settings::Settings::default();
    custom.model = "custom_model".to_string();
    custom.save(&paths.settings_file).unwrap();
    handle.shutdown();

    let (tx, _rx2) = std::sync::mpsc::channel();
    let second = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env.clone()).with_host_events(tx),
    )
    .unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();
    assert_eq!(
        client
            .settings_get()
            .unwrap()
            .settings
            .unwrap()
            .settings
            .model,
        "custom_model"
    );
    assert_eq!(second.import_outcome().status.as_str(), "already_imported");
    assert_eq!(
        fs::read(old_dir.join("config.toml")).unwrap(),
        b"model = \"scribe_v3_live\"\nlanguage = \"de\"\n"
    );
    second.shutdown();
}

#[test]
fn existing_new_settings_are_not_overwritten_on_first_startup() {
    let (dir, env, paths) = scratch();
    let old_dir = dir.path().join(".config/omarchy-scribe");
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(
        old_dir.join("config.toml"),
        "model = \"scribe_v2_realtime\"\n",
    )
    .unwrap();
    let mut custom = settings::Settings::default();
    custom.model = "keep_me".to_string();
    custom.save(&paths.settings_file).unwrap();
    let before = fs::read(&paths.settings_file).unwrap();

    let (tx, _rx) = std::sync::mpsc::channel();
    let handle = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env).with_host_events(tx),
    )
    .unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();
    assert_eq!(
        client
            .settings_get()
            .unwrap()
            .settings
            .unwrap()
            .settings
            .model,
        "keep_me"
    );
    assert_eq!(fs::read(&paths.settings_file).unwrap(), before);
    assert_eq!(
        handle.import_outcome().status.as_str(),
        "needs_confirmation"
    );
    assert!(!paths.import_report_file.exists());
}

#[test]
fn a_second_core_is_refused_while_the_lock_is_held() {
    let first = start(FakeState::new());
    let endpoint = door::endpoint_in(&first.paths.config_dir).unwrap();
    let (dir, env, _) = scratch();
    // Use the same HOME/XDG as the first core by constructing env from its dir.
    let shared_dir = first._dir.path();
    let shared_env = Env::new([("HOME", shared_dir.to_string_lossy().into_owned())]);
    let error = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(shared_env),
    )
    .unwrap_err();
    assert!(matches!(error, ControlError::AlreadyRunning), "{error:?}");
    assert!(error.to_string().contains("already running"));
    let after = door::endpoint_in(&first.paths.config_dir).unwrap();
    assert_eq!(after, endpoint, "the live endpoint is untouched");
    assert!(client(&first).ping().unwrap().ok);
    drop((dir, env));

    first.handle.shutdown();
    let (tx, _rx) = std::sync::mpsc::channel();
    let restarted = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(Env::new([(
            "HOME",
            shared_dir.to_string_lossy().into_owned(),
        )]))
        .with_host_events(tx),
    )
    .expect("the lock is released after shutdown");
    assert!(
        DoorClient::from_paths(&first.paths)
            .unwrap()
            .ping()
            .unwrap()
            .ok
    );
    restarted.shutdown();
}

#[test]
fn stale_endpoint_and_unlocked_lock_file_are_recovered() {
    let (dir, env, paths) = scratch();
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_dir.join("ipc.port"), "1\n").unwrap();
    fs::write(paths.config_dir.join("ipc.token"), "stale-token\n").unwrap();
    fs::write(paths.config_dir.join("instance.lock"), "pid 999999\n").unwrap();
    for file in ["ipc.port", "ipc.token", "instance.lock"] {
        fs::set_permissions(
            paths.config_dir.join(file),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    assert!(!door::forward_open(&paths.config_dir));
    assert!(!door::forward_ping(&paths.config_dir));

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env).with_host_events(tx),
    )
    .unwrap();
    let endpoint = door::endpoint_in(&paths.config_dir).unwrap();
    assert_ne!(endpoint.token, "stale-token");
    assert_ne!(endpoint.port, 1);
    assert!(DoorClient::from_paths(&paths).unwrap().ping().unwrap().ok);
    assert!(door::forward_open(&paths.config_dir));
    assert!(wait_for_event(&rx, |event| matches!(
        event,
        HostEvent::Open
    )));
    handle.shutdown();
    assert!(!paths.config_dir.join("ipc.port").exists());
    assert!(!paths.config_dir.join("ipc.token").exists());
    let _ = dir;
}

#[test]
fn lock_first_prepare_refuses_a_second_instance_without_touching_files() {
    let first = start(FakeState::new());
    let paths = first.paths.clone();
    let home = first._dir.path().to_path_buf();
    let env = Env::new([("HOME", home.to_string_lossy().into_owned())]);

    // While the first core holds the lock, a racing second launch must fail
    // before the importer/settings/history loaders can touch anything.
    let old_dir = home.join(".config/omarchy-scribe");
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(
        old_dir.join("config.toml"),
        "model = \"scribe_v2_realtime\"\nlanguage = \"tr\"\n",
    )
    .unwrap();
    fs::write(old_dir.join("api-key"), "old-fixture-key\n").unwrap();
    fs::create_dir_all(&paths.config_dir).unwrap();
    let marker_settings = br#"{"schema_version":1,"model":"marker-model"}"#;
    let corrupt_history = br#"{"schema_version":1,"entries":"SECRET_SENTINEL"}"#;
    fs::write(&paths.settings_file, marker_settings).unwrap();
    fs::write(&paths.history_file, corrupt_history).unwrap();
    assert!(!paths.import_report_file.exists());

    let error = control::prepare(&env, false).unwrap_err();
    assert!(matches!(error, ControlError::AlreadyRunning), "{error:?}");
    assert!(!paths.import_report_file.exists(), "no report written");
    assert!(!paths.key_file.exists(), "no key copied");
    assert_eq!(fs::read(&paths.settings_file).unwrap(), marker_settings);
    assert_eq!(fs::read(&paths.history_file).unwrap(), corrupt_history);
    assert!(
        !paths.history_file.with_extension("json.bak").exists(),
        "history was not opened/backed up"
    );

    let start_error = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env.clone()),
    )
    .unwrap_err();
    assert!(
        matches!(start_error, ControlError::AlreadyRunning),
        "{start_error:?}"
    );
    assert!(!paths.import_report_file.exists());
    assert_eq!(fs::read(&paths.settings_file).unwrap(), marker_settings);
    assert_eq!(fs::read(&paths.history_file).unwrap(), corrupt_history);
    assert!(!paths.history_file.with_extension("json.bak").exists());

    first.handle.shutdown();
    // Once the lock is free, prepare proceeds normally (existing new settings
    // still protect themselves from an implicit overwrite).
    let prepared = control::prepare(&env, false).expect("prepare succeeds after shutdown");
    let _ = prepared;
}

#[test]
fn prepare_then_start_prepared_uses_the_loaded_settings_and_import() {
    let (dir, env, paths) = scratch();
    let old_dir = dir.path().join(".config/omarchy-scribe");
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(
        old_dir.join("config.toml"),
        "model = \"scribe_v2_realtime\"\nosd = false\n",
    )
    .unwrap();
    let prepared = control::prepare(&env, false).unwrap();
    assert_eq!(prepared.settings.model, "scribe_v2_realtime");
    assert!(!prepared.settings.show_popup);
    assert_eq!(prepared.import.status.as_str(), "imported");
    assert!(paths.settings_file.is_file());
    let handle = control::start_prepared(
        FakeSession {
            state: FakeState::new(),
        },
        prepared,
        None,
        LiveStatus::default(),
    )
    .unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();
    let settings = client.settings_get().unwrap().settings.unwrap();
    assert_eq!(settings.settings.model, "scribe_v2_realtime");
    assert!(!settings.settings.show_popup);
    handle.shutdown();
}

#[test]
fn the_instance_lock_blocks_a_second_holder_and_recovers_after_drop() {
    let dir = tempfile::tempdir().unwrap();
    let first = InstanceLock::acquire_in(dir.path()).unwrap().unwrap();
    assert_eq!(
        fs::metadata(first.path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(InstanceLock::acquire_in(dir.path()).unwrap().is_none());
    let lock_path = first.path().to_path_buf();
    drop(first);
    assert_eq!(
        fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let third = InstanceLock::acquire_in(dir.path()).unwrap().unwrap();
    assert_eq!(third.path(), lock_path);
}

#[test]
fn overloaded_connections_are_bounded_and_the_door_survives() {
    let running = start(FakeState::new());
    let endpoint = door::endpoint_in(&running.paths.config_dir).unwrap();
    let mut held = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        let stream = TcpStream::connect(("127.0.0.1", endpoint.port)).unwrap();
        held.push(stream);
    }
    // Give the accept loop a moment to count them.
    std::thread::sleep(Duration::from_millis(80));
    let mut extra = TcpStream::connect(("127.0.0.1", endpoint.port)).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut byte = [0u8; 1];
    let read = extra.read(&mut byte).unwrap_or(0);
    assert_eq!(read, 0, "over-limit connection is closed without a task");
    drop(extra);
    drop(held);
    // The accept loop is still alive once the connections drain.
    wait_for("door to answer ping after overload", || {
        client(&running).ping().is_ok_and(|response| response.ok)
    });
}

#[test]
fn forward_helpers_fail_fast_against_a_non_speaking_listener() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            // Accept and never answer: the forward budget must still fire.
            std::thread::sleep(Duration::from_millis(1000));
            drop(stream);
        }
    });
    let (_dir, _env, paths) = scratch();
    door::publish_endpoint_in(&paths.config_dir, port, "stale-token").unwrap();
    let started = Instant::now();
    assert!(!door::forward_open(&paths.config_dir));
    assert!(
        started.elapsed() < Duration::from_millis(1000),
        "forward helpers must use the short budget: {:?}",
        started.elapsed()
    );
    let _ = held.join();
}

#[test]
fn door_client_reports_not_running_for_a_missing_or_stale_endpoint() {
    let (dir, _env, paths) = scratch();
    let error = DoorClient::from_paths(&paths).unwrap_err();
    assert_eq!(error, DoorError::NotRunning);
    assert_eq!(error.to_string(), "Warp Scribe is not running");

    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_dir.join("ipc.port"), "1\n").unwrap();
    fs::write(paths.config_dir.join("ipc.token"), "stale-token\n").unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();
    assert!(client.ping().is_err(), "a dead port is not a running app");
    assert!(!door::forward_open(&paths.config_dir));
    assert!(!door::forward(&paths.config_dir, Command::Open));
    let _ = dir;
}

#[test]
fn window_box_command_updates_snapshot_and_file_without_clobbering() {
    let (dir, env, paths) = scratch();
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(
        &paths.settings_file,
        r#"{"schema_version":1,"model":"custom_model","future_unknown":{"keep":true},"window_box":null}"#,
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = control::start(
        FakeSession {
            state: FakeState::new(),
        },
        ControlConfig::new(env).with_host_events(tx),
    )
    .unwrap();
    let client = DoorClient::from_paths(&paths).unwrap();

    assert_eq!(Command::WindowBox.as_str(), "window_box");
    assert_eq!(Command::parse("window_box"), Some(Command::WindowBox));
    assert!(
        !settings::FIELDS.contains(&"window_box"),
        "window_box stays a serialized door command, not a CLI setting"
    );
    let box1 = settings::WindowBox {
        x: 10,
        y: 20,
        w: 1200,
        h: 800,
    };
    let request = warp_scribe_core::door::Request::set_window_box("tok", Some(box1));
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["command"], "window_box");
    assert_eq!(
        value["window_box"],
        json!({"x": 10, "y": 20, "w": 1200, "h": 800})
    );
    assert!(value.get("settings").is_none());
    assert!(value.get("id").is_none());
    assert!(value.get("confirm").is_none());
    let cleared =
        serde_json::to_value(warp_scribe_core::door::Request::set_window_box("tok", None)).unwrap();
    assert_eq!(cleared["command"], "window_box");
    assert!(
        cleared.get("window_box").is_none(),
        "None clears the box and omits the field"
    );

    // DoorClient::set_window_box updates the in-memory snapshot and the file.
    let response = client.set_window_box(Some(box1)).unwrap();
    assert!(response.ok, "{response:?}");
    let snapshot = response.settings.clone().unwrap();
    assert_eq!(snapshot.settings.window_box, Some(box1));
    assert_eq!(snapshot.settings.model, "custom_model");
    let get = client.settings_get().unwrap().settings.unwrap();
    assert_eq!(get.settings.window_box, Some(box1));
    let read_file = || -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(&paths.settings_file).unwrap()).unwrap()
    };
    let file = read_file();
    assert_eq!(
        file["window_box"],
        json!({"x": 10, "y": 20, "w": 1200, "h": 800})
    );
    assert_eq!(file["future_unknown"], json!({"keep": true}));
    assert_eq!(file["model"], "custom_model");
    assert_eq!(
        fs::metadata(&paths.settings_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let mut saw_settings = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(HostEvent::Settings(settings)) if settings.settings.window_box == Some(box1) => {
                saw_settings = true;
                break;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(saw_settings, "window_box emits HostEvent::Settings");

    // CoreHandle::set_window_box clamps through WindowBox::sane.
    let clamped = handle
        .set_window_box(Some(settings::WindowBox {
            x: -999_999,
            y: 999_999,
            w: 999_999,
            h: 999_999,
        }))
        .unwrap();
    assert!(clamped.ok);
    let expected = settings::WindowBox {
        x: -settings::MAX_WINDOW_ORIGIN,
        y: settings::MAX_WINDOW_ORIGIN,
        w: settings::MAX_WINDOW_SIDE,
        h: settings::MAX_WINDOW_SIDE,
    };
    assert_eq!(
        clamped.settings.unwrap().settings.window_box,
        Some(expected)
    );
    let file = read_file();
    assert_eq!(file["window_box"], json!(expected));
    assert_eq!(file["future_unknown"], json!({"keep": true}));

    // A box below the window floor is dropped to None, not an error.
    let dropped = client
        .set_window_box(Some(settings::WindowBox {
            x: 0,
            y: 0,
            w: 100,
            h: 100,
        }))
        .unwrap();
    assert!(dropped.ok);
    assert_eq!(dropped.settings.unwrap().settings.window_box, None);
    assert_eq!(read_file()["window_box"], serde_json::Value::Null);

    // A window_box update and a normal settings_set do not clobber each other
    // (window box, model, and unknown keys all survive).
    let box2 = settings::WindowBox {
        x: 11,
        y: 22,
        w: 1024,
        h: 768,
    };
    assert!(client.set_window_box(Some(box2)).unwrap().ok);
    let mut changes = BTreeMap::new();
    changes.insert("model".to_string(), "scribe_v2_realtime".to_string());
    assert!(client.settings_set(changes).unwrap().ok);
    let after = client.settings_get().unwrap().settings.unwrap();
    assert_eq!(after.settings.window_box, Some(box2));
    assert_eq!(after.settings.model, "scribe_v2_realtime");
    let file = read_file();
    assert_eq!(file["window_box"], json!(box2));
    assert_eq!(file["future_unknown"], json!({"keep": true}));

    // Clearing removes the box while keeping other fields/unknown keys.
    let cleared = handle.set_window_box(None).unwrap();
    assert!(cleared.ok);
    assert_eq!(cleared.settings.unwrap().settings.window_box, None);
    let file = read_file();
    assert_eq!(file["window_box"], serde_json::Value::Null);
    assert_eq!(file["future_unknown"], json!({"keep": true}));
    assert_eq!(file["model"], "scribe_v2_realtime");

    // A malformed window_box payload is refused without touching the file.
    let endpoint = door::endpoint_in(&paths.config_dir).unwrap();
    let before = fs::read(&paths.settings_file).unwrap();
    let bad = raw_request(
        endpoint.port,
        &json!({
            "version": 1,
            "app": "warp-scribe",
            "token": endpoint.token,
            "command": "window_box",
            "window_box": "not a box",
        })
        .to_string(),
    );
    assert_eq!(bad["ok"], false);
    assert!(
        bad["error"].as_str().unwrap().contains("window_box"),
        "{bad}"
    );
    assert_eq!(fs::read(&paths.settings_file).unwrap(), before);

    handle.shutdown();
    let _ = dir;
}
