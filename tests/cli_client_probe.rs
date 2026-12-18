//! T20: CLI parser, lifecycle commands and door integration against a real
//! temporary core (scripted fake session; scratch HOME) plus addon status /
//! install / uninstall against scratch user paths and a fake systemctl.
//! No live audio, API, fcitx5 service or system directory is touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use warp_scribe_core::addon_install::{
    AddonStatusReport, LoaderRoute, PAYLOAD_CONF, PAYLOAD_LIBRARY,
};
use warp_scribe_core::control::{self, ControlConfig, CoreHandle};
use warp_scribe_core::door::{LiveStatus, StatusSnapshot};
use warp_scribe_core::inject::DictationVerb;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::session::{Phase, Pump, SessionControl, SessionError, Snapshot};

const CLI: &str = env!("CARGO_BIN_EXE_warp-scribe-cli");

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().expect("scratch dir")
}

/// Scratch-only environment for a CLI child. On Windows the data root comes
/// from USERPROFILE first, and Winsock's service-provider catalogue needs the
/// system root: a fully cleared environment without it makes even a loopback
/// connect fail with `os error 10106`.
fn cli_command(home: &Path) -> Command {
    let mut command = Command::new(CLI);
    command.env_clear().env("HOME", home);
    #[cfg(windows)]
    {
        command.env("USERPROFILE", home);
        command.env("TEMP", home).env("TMP", home);
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", &system_root);
            command.env("windir", &system_root);
        }
        if let Some(system_drive) = std::env::var_os("SystemDrive") {
            command.env("SystemDrive", system_drive);
        }
    }
    command
}

fn cli(home: &Path, args: &[&str]) -> Output {
    let mut command = cli_command(home);
    command.args(args).output().expect("spawn warp-scribe-cli")
}

#[cfg(unix)]
fn cli_env(home: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut command = cli_command(home);
    command.args(args);
    for (key, value) in extra {
        command.env(key, value);
    }
    command.output().expect("spawn warp-scribe-cli")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr")
}

// ---------------------------------------------------------------------------
// Scripted session behind a real temporary core and door
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FakeState {
    phase: Arc<Mutex<Phase>>,
    snapshot: Arc<Mutex<Snapshot>>,
    calls: Arc<Mutex<Vec<String>>>,
    busy: Arc<AtomicBool>,
}

impl FakeState {
    fn new(snapshot: Snapshot) -> Self {
        let phase = snapshot.phase;
        Self {
            phase: Arc::new(Mutex::new(phase)),
            snapshot: Arc::new(Mutex::new(snapshot)),
            calls: Arc::new(Mutex::new(Vec::new())),
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }
}

struct FakeSession {
    state: FakeState,
}

impl SessionControl for FakeSession {
    async fn start(&mut self, verb: DictationVerb) -> Result<(), SessionError> {
        self.state
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(format!("start:{verb:?}"));
        if self.state.busy.load(Ordering::SeqCst) {
            return Err(SessionError::Busy);
        }
        *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Phase::Recording;
        let mut snapshot = self
            .state
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshot.phase = Phase::Recording;
        snapshot.last_error = None;
        Ok(())
    }

    async fn pump(&mut self) -> Result<Pump, SessionError> {
        if *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            == Phase::Recording
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
            Ok(Pump::Continue)
        } else {
            Ok(Pump::Finished)
        }
    }

    async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        self.state
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("stop".to_string());
        *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Phase::Idle;
        let mut snapshot = self
            .state
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshot.phase = Phase::Idle;
        snapshot.spool = None;
        Ok(snapshot.clone())
    }

    async fn update_keyterms(&mut self, _keyterms: &[String]) -> Result<(), SessionError> {
        Ok(())
    }

    async fn cancel(&mut self) {
        *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Phase::Idle;
    }

    async fn abort_connecting(&mut self) {
        *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Phase::Idle;
    }

    fn status(&self) -> Snapshot {
        self.state
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn phase(&self) -> Phase {
        *self
            .state
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn idle_snapshot() -> Snapshot {
    Snapshot {
        phase: Phase::Idle,
        elapsed: Duration::ZERO,
        phase_elapsed: Duration::ZERO,
        model: "scribe_v3_live".to_string(),
        last_error: None,
        last_transcript: None,
        spool: None,
    }
}

struct Running {
    // Drop order: shut the core down before removing the scratch directory.
    handle: CoreHandle,
    home: PathBuf,
    paths: Paths,
    state: FakeState,
    _dir: tempfile::TempDir,
}

fn start_core(snapshot: Snapshot, live: LiveStatus) -> Running {
    let dir = scratch();
    let home = dir.path().to_path_buf();
    let env = Env::new([("HOME", home.to_string_lossy().into_owned())]);
    let paths = Paths::discover(&env).unwrap();
    let state = FakeState::new(snapshot);
    let config = ControlConfig::new(env).with_live(live);
    let handle = control::start(
        FakeSession {
            state: state.clone(),
        },
        config,
    )
    .expect("temporary core starts");
    Running {
        handle,
        home,
        paths,
        state,
        _dir: dir,
    }
}

fn live_ready() -> LiveStatus {
    LiveStatus {
        addon_loaded: true,
        probe_ok: true,
        fallback_reason: None,
    }
}

// ---------------------------------------------------------------------------
// Lifecycle commands against a real temporary core
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_commands_work_and_quit_goes_through_the_core_graceful_path() {
    let running = start_core(idle_snapshot(), live_ready());
    let home = running.home.as_path();

    let output = cli(home, &["status", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let status: StatusSnapshot = serde_json::from_str(stdout(&output).trim()).unwrap();
    assert_eq!(status.phase, "idle");
    assert_eq!(status.model, "scribe_v3_live");
    assert!(status.live.addon_loaded && status.live.probe_ok);
    assert_eq!(status.live.fallback_reason, None);

    let output = cli(home, &["status"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("phase: idle"), "{text}");
    assert!(text.contains("model: scribe_v3_live"), "{text}");
    assert!(
        text.contains("live: addon_loaded=true probe_ok=true fallback_reason=none"),
        "{text}"
    );
    assert!(text.contains("live state: live"), "{text}");
    assert!(stderr(&output).is_empty());

    // start is distinct from stop and uses the running door only.
    let output = cli(home, &["start"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    assert!(
        running
            .state
            .calls()
            .iter()
            .any(|call| call == "start:Start")
    );
    let status: StatusSnapshot =
        serde_json::from_str(stdout(&cli(home, &["status", "--json"])).trim()).unwrap();
    assert_eq!(status.phase, "recording");

    let output = cli(home, &["stop"]);
    assert!(output.status.success(), "{output:?}");
    assert!(running.state.calls().iter().any(|call| call == "stop"));
    let status: StatusSnapshot =
        serde_json::from_str(stdout(&cli(home, &["status", "--json"])).trim()).unwrap();
    assert_eq!(status.phase, "idle");

    // toggle starts from idle and stops from recording.
    assert!(cli(home, &["toggle"]).status.success());
    let status: StatusSnapshot =
        serde_json::from_str(stdout(&cli(home, &["status", "--json"])).trim()).unwrap();
    assert_eq!(status.phase, "recording");
    assert!(cli(home, &["toggle"]).status.success());
    let status: StatusSnapshot =
        serde_json::from_str(stdout(&cli(home, &["status", "--json"])).trim()).unwrap();
    assert_eq!(status.phase, "idle");

    let output = cli(home, &["quit"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    // The core's quit path stops the session, unpublishes the endpoint,
    // releases the lock and exits; wait for that before inspecting files.
    running.handle.wait();
    assert!(running.handle.is_finished());
    assert!(
        running.state.calls().last().map(String::as_str) == Some("stop"),
        "quit must go through the core stop path: {:?}",
        running.state.calls()
    );
    assert!(!running.paths.ipc_port_file.exists());
    assert!(!running.paths.ipc_token_file.exists());
    // The lock file stays as a diagnostic, but the operating-system lock is
    // released by the graceful quit and can be acquired again.
    // Other tests in this binary spawn short-lived child processes; a fork
    // that lands while the lock file is open can briefly inherit its
    // close-on-exec descriptor. Retry for a moment rather than racing that
    // unrelated child, while still failing if the lock is genuinely stuck.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match warp_scribe_core::instance::InstanceLock::acquire(&running.paths.instance_lock_file)
            .expect("lock check")
        {
            Some(lock) => {
                drop(lock);
                break;
            }
            None if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            None => panic!("quit must release the instance lock"),
        }
    }

    // With the endpoint gone the same hold command no longer launches or
    // touches anything.
    let output = cli(home, &["status"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
    assert!(output.stdout.is_empty());
}

#[test]
fn status_json_mirrors_the_core_snapshot_and_human_output_names_fallback() {
    let mut snapshot = idle_snapshot();
    snapshot.last_error = Some("last failure".to_string());
    snapshot.last_transcript = Some("merhaba dunya".to_string());
    snapshot.spool = Some(PathBuf::from("/tmp/warp-scribe-test.wav"));
    snapshot.elapsed = Duration::from_millis(1500);
    snapshot.phase_elapsed = Duration::from_millis(1000);
    let live = LiveStatus {
        addon_loaded: true,
        probe_ok: false,
        fallback_reason: Some("no focused text input".to_string()),
    };
    let running = start_core(snapshot, live);
    let home = running.home.as_path();

    let output = cli(home, &["status", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert_eq!(
        text.trim().lines().count(),
        1,
        "one JSON object line: {text:?}"
    );
    let status: StatusSnapshot = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(status.phase, "idle");
    assert_eq!(status.model, "scribe_v3_live");
    assert_eq!(status.last_error.as_deref(), Some("last failure"));
    assert_eq!(status.last_transcript.as_deref(), Some("merhaba dunya"));
    assert_eq!(status.spool.as_deref(), Some("/tmp/warp-scribe-test.wav"));
    assert_eq!(
        status.live,
        LiveStatus {
            addon_loaded: true,
            probe_ok: false,
            fallback_reason: Some("no focused text input".to_string()),
        }
    );
    assert_eq!(status.phase_elapsed_ms, 1000);
    assert!(status.elapsed_ms >= 1500);

    let human = stdout(&cli(home, &["status"]));
    assert!(human.contains("phase: idle"), "{human}");
    assert!(human.contains("elapsed: 1.5s"), "{human}");
    assert!(human.contains("phase elapsed: 1.0s"), "{human}");
    assert!(human.contains("model: scribe_v3_live"), "{human}");
    assert!(
        human.contains(
            "live: addon_loaded=true probe_ok=false fallback_reason=no focused text input"
        ),
        "{human}"
    );
    assert!(
        human.contains("live state: fallback (no focused text input)"),
        "{human}"
    );
    assert!(human.contains("last error: last failure"), "{human}");
    assert!(human.contains("last transcript: merhaba dunya"), "{human}");
    assert!(
        human.contains("spool: /tmp/warp-scribe-test.wav"),
        "{human}"
    );
}

#[test]
fn blocked_start_reports_once_and_never_prints_the_transcript() {
    let mut snapshot = idle_snapshot();
    snapshot.last_transcript = Some("gizli transkript".to_string());
    let running = start_core(snapshot, live_ready());
    running.state.set_busy(true);
    let home = running.home.as_path();

    let output = cli(home, &["start"]);
    assert_eq!(output.status.code(), Some(1));
    let err = stderr(&output);
    assert_eq!(
        err.lines().collect::<Vec<_>>(),
        vec!["warp-scribe-cli: a dictation session is already running"],
        "the failure is reported exactly once"
    );
    assert!(!err.contains("gizli"));
    assert!(output.stdout.is_empty());
}

#[test]
fn no_running_app_exits_one_without_launching_or_touching_stale_files() {
    let dir = scratch();
    let home = dir.path();
    for args in [
        &["start"][..],
        &["stop"][..],
        &["toggle"][..],
        &["status"][..],
        &["status", "--json"][..],
        &["quit"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
        assert!(output.stdout.is_empty());
    }
    assert!(
        !home.join(".warp").exists(),
        "a missing app must not create state or launch anything"
    );

    // A stale endpoint pair (port with no listener) is left byte-identical:
    // no lock/port cleanup or new state is performed by the CLI.
    let config_dir = home.join(".warp/scribe");
    fs::create_dir_all(&config_dir).unwrap();
    let unused_port = {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    warp_scribe_core::door::publish_endpoint_in(&config_dir, unused_port, "stale-token").unwrap();
    let port_before = fs::read(config_dir.join("ipc.port")).unwrap();
    let token_before = fs::read(config_dir.join("ipc.token")).unwrap();
    for args in [&["start"][..], &["status"][..]] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert_eq!(stderr(&output).trim(), "Warp Scribe is not running");
    }
    assert_eq!(fs::read(config_dir.join("ipc.port")).unwrap(), port_before);
    assert_eq!(
        fs::read(config_dir.join("ipc.token")).unwrap(),
        token_before
    );
    let entries: Vec<String> = fs::read_dir(&config_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "no lock/new file was created: {entries:?}"
    );
}

#[test]
fn help_version_and_usage_exit_codes() {
    let dir = scratch();
    let home = dir.path();

    for arg in ["--version", "-V"] {
        let output = cli(home, &[arg]);
        assert!(output.status.success(), "{arg}: {output:?}");
        assert_eq!(stdout(&output).trim(), warp_scribe_core::version_line());
    }
    for arg in ["--help", "-h", "help"] {
        let output = cli(home, &[arg]);
        assert!(output.status.success(), "{arg}: {output:?}");
        let text = stdout(&output);
        assert!(text.contains("Usage: warp-scribe-cli"), "{text}");
        assert!(text.contains("status [--json]"), "{text}");
        assert!(text.contains("addon status [--json]"), "{text}");
        assert!(text.contains("start"), "{text}");
    }
    assert!(
        !home.join(".warp").exists(),
        "help/version must not resolve or create app state"
    );

    let output = cli(home, &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("Usage: warp-scribe-cli"));
    assert!(output.stdout.is_empty());

    for args in [
        &["frobnicate"][..],
        &["status", "--bogus"][..],
        &["start", "extra"][..],
        &["status", "--json", "--json"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(!stderr(&output).is_empty(), "{args:?}");
    }

    // The fcitx5 addon parser exists only on Unix. On Windows the addon
    // command is answered by its own platform-honest refusal (exit 1, or
    // `--help` exit 0), covered in `addon_cli_windows` below.
    #[cfg(unix)]
    for args in [
        &["addon"][..],
        &["addon", "bogus"][..],
        &["addon", "status", "--bogus"][..],
        &["addon", "uninstall", "--dry-run"][..],
    ] {
        let output = cli(home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(!stderr(&output).is_empty(), "{args:?}");
    }

    let output = cli(home, &["addon", "--help"]);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("Usage: warp-scribe-cli addon"));
}

#[test]
fn cold_status_and_start_against_a_temporary_core_are_fast() {
    let running = start_core(idle_snapshot(), live_ready());
    let home = running.home.as_path();

    let measure = |args: &[&str]| -> Duration {
        let start = Instant::now();
        let output = cli(home, args);
        let elapsed = start.elapsed();
        assert!(output.status.success(), "{args:?}: {output:?}");
        elapsed
    };

    let version = measure(&["--version"]);
    let mut status_times = Vec::new();
    for _ in 0..3 {
        status_times.push(measure(&["status", "--json"]));
    }
    let mut start_times = Vec::new();
    for _ in 0..3 {
        let _ = cli(home, &["stop"]);
        start_times.push(measure(&["start"]));
    }
    let _ = cli(home, &["stop"]);

    let stats = |label: &str, times: &[Duration]| {
        let ms: Vec<f64> = times
            .iter()
            .map(|time| time.as_secs_f64() * 1000.0)
            .collect();
        let min = ms.iter().copied().fold(f64::INFINITY, f64::min);
        let max = ms.iter().copied().fold(0.0_f64, f64::max);
        let avg = ms.iter().sum::<f64>() / ms.len() as f64;
        println!("{label}: min={min:.1}ms avg={avg:.1}ms max={max:.1}ms samples={ms:?}");
        (min, avg, max)
    };
    println!(
        "cli --version cold: {:.1}ms",
        version.as_secs_f64() * 1000.0
    );
    let (_, _, status_max) = stats("cli status --json (temp core)", &status_times);
    let (_, _, start_max) = stats("cli start (temp core)", &start_times);
    assert!(
        status_max < 1000.0,
        "status should be well under a second, was {status_max:.1}ms"
    );
    assert!(
        start_max < 1000.0,
        "start should be well under a second, was {start_max:.1}ms"
    );
}

// ---------------------------------------------------------------------------
// Addon CLI commands: scratch user paths, fake systemctl, no real service
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod addon_cli {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct AddonScratch {
        dir: tempfile::TempDir,
        home: PathBuf,
        data: PathBuf,
        config: PathBuf,
        bin: PathBuf,
        log: PathBuf,
    }

    impl AddonScratch {
        fn new(with_payload: bool) -> Self {
            let dir = scratch();
            let home = dir.path().join("home");
            let data = home.join(".local/share");
            let config = home.join(".config");
            let bin = dir.path().join("bin");
            fs::create_dir_all(&bin).unwrap();
            if with_payload {
                let payload = data.join("warp-scribe/fcitx5");
                fs::create_dir_all(&payload).unwrap();
                fs::write(payload.join(PAYLOAD_LIBRARY), b"fixture addon library").unwrap();
                fs::write(
                    payload.join(PAYLOAD_CONF),
                    b"[Addon]\nName=Warp Scribe commit\nLibrary=libwarp_scribe_commit\nVersion=0.0.0-test\n",
                )
                .unwrap();
            }
            let log = dir.path().join("systemctl.log");
            let script = bin.join("systemctl");
            fs::write(
                &script,
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$WARP_SCRIBE_FAKE_SYSTEMCTL_LOG\"\nexit 1\n",
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            Self {
                home,
                data,
                config,
                bin,
                log,
                dir,
            }
        }

        fn run(&self, args: &[&str]) -> Output {
            let path = self.bin.to_string_lossy().into_owned();
            let log = self.log.to_string_lossy().into_owned();
            let data = self.data.to_string_lossy().into_owned();
            let config = self.config.to_string_lossy().into_owned();
            cli_env(
                &self.home,
                args,
                &[
                    ("PATH", path.as_str()),
                    ("XDG_DATA_HOME", data.as_str()),
                    ("XDG_CONFIG_HOME", config.as_str()),
                    ("WARP_SCRIBE_FAKE_SYSTEMCTL_LOG", log.as_str()),
                ],
            )
        }

        fn systemctl_calls(&self) -> Vec<String> {
            fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn addon_conf(&self) -> PathBuf {
            self.data.join("fcitx5/addon/warp_scribe_commit.conf")
        }
    }

    #[test]
    fn addon_status_install_uninstall_use_only_scratch_user_paths() {
        let scratch = AddonScratch::new(true);

        // Dry-run plan uses the core plan and writes nothing.
        let output = scratch.run(&["addon", "install", "--dry-run"]);
        assert!(output.status.success(), "{output:?}");
        let text = stdout(&output);
        assert!(text.contains("dry run; nothing was written"), "{text}");
        assert!(text.contains("create"), "{text}");
        assert!(text.contains("manual fallback/restart steps:"), "{text}");
        assert!(!scratch.addon_conf().exists(), "dry run must not write");
        let calls = scratch.systemctl_calls();
        assert!(
            calls.iter().all(|call| call.contains("--user show")),
            "{calls:?}"
        );

        // Read-only JSON status parses and reports missing install + fallback.
        let output = scratch.run(&["addon", "status", "--json"]);
        assert!(output.status.success(), "{output:?}");
        let report: AddonStatusReport = serde_json::from_str(stdout(&output).trim()).unwrap();
        assert!(!report.installed);
        assert!(report.library_installed);
        assert!(!report.conf_installed);
        assert!(matches!(report.route, LoaderRoute::Unavailable { .. }));
        assert!(
            report
                .manual_steps
                .iter()
                .any(|step| step.contains("FCITX_ADDON_DIRS=")),
            "{:?}",
            report.manual_steps
        );
        assert!(
            report
                .manual_steps
                .iter()
                .any(|step| step.contains("restart fcitx5 yourself")),
            "{:?}",
            report.manual_steps
        );

        // Human status is read-only and names installation and fallback state.
        let output = scratch.run(&["addon", "status"]);
        assert!(output.status.success(), "{output:?}");
        let text = stdout(&output);
        assert!(text.contains("addon: not installed"), "{text}");
        assert!(text.contains("loader route: unavailable"), "{text}");
        assert!(text.contains("manual fallback/restart steps:"), "{text}");
        assert!(text.contains("FCITX_ADDON_DIRS="), "{text}");
        assert!(text.contains("restart fcitx5 yourself"), "{text}");

        // Install writes only scratch user files; no drop-in and no reload.
        let output = scratch.run(&["addon", "install"]);
        assert!(output.status.success(), "{output:?}");
        let text = stdout(&output);
        assert!(text.contains("addon install: changed"), "{text}");
        assert!(text.contains("changed: true"), "{text}");
        assert!(text.contains("create"), "{text}");
        assert!(text.contains("warp_scribe_commit.conf"), "{text}");
        assert!(text.contains("daemon-reload: not needed"), "{text}");
        assert!(text.contains("manual fallback/restart steps:"), "{text}");
        assert!(scratch.addon_conf().is_file());
        assert!(
            !scratch.config.join("systemd").exists(),
            "no drop-in on unavailable route"
        );
        assert!(
            scratch
                .systemctl_calls()
                .iter()
                .all(|call| !call.contains("daemon-reload")),
            "install without a drop-in must not reload: {:?}",
            scratch.systemctl_calls()
        );

        // Idempotent second run changes nothing.
        let output = scratch.run(&["addon", "install"]);
        assert!(output.status.success(), "{output:?}");
        let text = stdout(&output);
        assert!(text.contains("addon install: unchanged"), "{text}");
        assert!(text.contains("changed: false"), "{text}");
        assert!(text.contains("unchanged"), "{text}");
        assert!(
            scratch
                .systemctl_calls()
                .iter()
                .all(|call| !call.contains("daemon-reload"))
        );

        let output = scratch.run(&["addon", "status"]);
        assert!(output.status.success(), "{output:?}");
        assert!(
            stdout(&output).contains("addon: installed"),
            "{:?}",
            stdout(&output)
        );

        // Uninstall removes only owned files; no reload without a drop-in.
        let output = scratch.run(&["addon", "uninstall"]);
        assert!(output.status.success(), "{output:?}");
        let text = stdout(&output);
        assert!(text.contains("addon uninstall: changed"), "{text}");
        assert!(text.contains("remove"), "{text}");
        assert!(text.contains("changed: true"), "{text}");
        assert!(text.contains("daemon-reload: not needed"), "{text}");
        assert!(!scratch.addon_conf().exists());
        assert!(
            scratch
                .systemctl_calls()
                .iter()
                .all(|call| !call.contains("daemon-reload"))
        );

        // A second uninstall is a no-op.
        let output = scratch.run(&["addon", "uninstall"]);
        assert!(output.status.success(), "{output:?}");
        let text = stdout(&output);
        assert!(text.contains("addon uninstall: unchanged"), "{text}");
        assert!(text.contains("changed: false"), "{text}");
        assert!(!scratch.config.join("systemd").exists());
        let _ = scratch.dir.path();
    }

    #[test]
    fn addon_install_missing_payload_fails_before_touching_the_system_probe() {
        let scratch = AddonScratch::new(false);
        let output = scratch.run(&["addon", "install"]);
        assert_eq!(output.status.code(), Some(1));
        let err = stderr(&output);
        assert!(err.contains("no usable fcitx5 addon payload"), "{err}");
        assert!(err.contains(PAYLOAD_LIBRARY), "{err}");
        assert!(output.stdout.is_empty());
        assert!(
            scratch.systemctl_calls().is_empty(),
            "missing payload must fail before probing systemd: {:?}",
            scratch.systemctl_calls()
        );
        assert!(!scratch.config.exists());

        // An explicit WARP_SCRIBE_ADDON_DIR is authoritative and never falls
        // back: an incomplete override names the env var.
        let empty = scratch.dir.path().join("incomplete");
        fs::create_dir_all(&empty).unwrap();
        let empty_path = empty.to_string_lossy().into_owned();
        let output = cli_env(
            &scratch.home,
            &["addon", "install"],
            &[("WARP_SCRIBE_ADDON_DIR", empty_path.as_str())],
        );
        assert_eq!(output.status.code(), Some(1));
        assert!(
            stderr(&output).contains("WARP_SCRIBE_ADDON_DIR is set but incomplete"),
            "{:?}",
            stderr(&output)
        );
    }

    #[test]
    fn addon_commands_require_home_without_probing() {
        let dir = scratch();
        let home = dir.path().join("no-home");
        let output = Command::new(CLI)
            .args(["addon", "status"])
            .env_clear()
            .output()
            .expect("spawn CLI");
        assert_eq!(output.status.code(), Some(1));
        assert!(
            stderr(&output).contains("home directory"),
            "{:?}",
            stderr(&output)
        );
        assert!(!home.exists());
    }
}

// ---------------------------------------------------------------------------
// Windows: the fcitx5 addon CLI surface is absent and says so without writing
// anything or probing a service manager / registry.
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod addon_cli_windows {
    use super::*;

    #[test]
    fn addon_commands_refuse_honestly_on_windows_without_touching_scratch_state() {
        let dir = scratch();
        let home = dir.path().join("profile");
        fs::create_dir_all(&home).unwrap();
        let expected = "the fcitx5 addon commands are Linux-only; Windows uses the built-in dictation shortcut input engine";

        for args in [
            &["addon"][..],
            &["addon", "status"][..],
            &["addon", "install", "--dry-run"][..],
            &["addon", "uninstall"][..],
            &["addon", "bogus"][..],
        ] {
            let output = cli(&home, args);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
            assert_eq!(
                stderr(&output).trim(),
                format!("warp-scribe-cli: {expected}")
            );
        }

        // `--json` stays machine-readable and carries the same unsupported
        // answer; it is not a Linux addon report.
        for args in [
            &["addon", "status", "--json"][..],
            &["addon", "install", "--json"][..],
        ] {
            let output = cli(&home, args);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
            let value: serde_json::Value =
                serde_json::from_str(stdout(&output).trim()).expect("one JSON object");
            assert_eq!(value["ok"], false);
            assert_eq!(value["supported"], false);
            assert_eq!(value["error"], expected);
        }

        // Help is available and states the platform route.
        let help = cli(&home, &["addon", "--help"]);
        assert!(help.status.success(), "{help:?}");
        let text = stdout(&help);
        assert!(text.contains("Usage: warp-scribe-cli addon"), "{text}");
        assert!(text.contains(expected), "{text}");
        assert!(help.stderr.is_empty(), "{help:?}");

        // None of the refusals resolved or wrote app state, and no home was
        // needed for them: they answer before the door or addon paths.
        let entries: Vec<_> = fs::read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(entries.is_empty(), "scratch profile changed: {entries:?}");
        let output = Command::new(CLI)
            .args(["addon", "status", "--json"])
            .env_clear()
            .env(
                "SystemRoot",
                std::env::var_os("SystemRoot").unwrap_or_default(),
            )
            .output()
            .expect("spawn CLI without a home");
        assert_eq!(output.status.code(), Some(1));
        let value: serde_json::Value = serde_json::from_str(stdout(&output).trim()).unwrap();
        assert_eq!(value["supported"], false);
    }
}
