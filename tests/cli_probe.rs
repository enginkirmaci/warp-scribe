//! T21 CLI+core integration probe: the `warp-scribe-cli` lifecycle commands
//! talk to the real app's core door, and the app exits cleanly on `quit`.
//!
//! Only commands that never start a take are run automatically (`status`,
//! `quit`, and the no-app error paths): no microphone, API key, fcitx5 or
//! compositor is touched. `start`/`stop` live dictation is the owner-assisted
//! trial.

#![cfg(target_os = "linux")]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use warp_scribe_core::paths::Paths;

const APP: &str = env!("CARGO_BIN_EXE_warp-scribe");
const CLI: &str = env!("CARGO_BIN_EXE_warp-scribe-cli");

struct Scratch {
    home: tempfile::TempDir,
    runtime: std::path::PathBuf,
    bus: std::path::PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let home = tempfile::Builder::new()
            .prefix("warp-scribe-cli-probe-")
            .tempdir()
            .expect("scratch home");
        let runtime = home.path().join("runtime");
        std::fs::create_dir_all(&runtime).expect("runtime dir");
        let bus = home.path().join("no-bus");
        Self { home, runtime, bus }
    }

    fn paths(&self) -> Paths {
        Paths::for_home(self.home.path())
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("XDG_RUNTIME_DIR", &self.runtime)
            // Unreachable session bus: the tray reports unavailable instead of
            // touching the owner's SNI host; the core door is loopback only.
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.bus.display()),
            )
            .stdin(Stdio::null());
        command
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn spawn(scratch: &Scratch, args: &[&str]) -> Self {
        let stdout = std::fs::File::create(scratch.home.path().join("app.stdout")).unwrap();
        let stderr = std::fs::File::create(scratch.home.path().join("app.stderr")).unwrap();
        let child = scratch
            .command(APP, args)
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("the app starts");
        Self(Some(child))
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = match self.0.as_mut() {
                Some(child) => child.try_wait().ok(),
                None => None,
            };
            match status {
                Some(Some(status)) => {
                    self.0.take();
                    return Some(status);
                }
                Some(None) => {}
                None => return None,
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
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
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn cli(scratch: &Scratch, args: &[&str]) -> std::process::Output {
    scratch
        .command(CLI, args)
        .output()
        .expect("warp-scribe-cli runs")
}

#[test]
fn cli_status_and_quit_drive_the_running_app() {
    let scratch = Scratch::new();
    let paths = scratch.paths();
    let mut app = ChildGuard::spawn(&scratch, &["--background"]);
    assert!(
        wait_until(
            || {
                (paths.ipc_port_file.is_file() && paths.ipc_token_file.is_file())
                    || app
                        .0
                        .as_mut()
                        .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
            },
            Duration::from_secs(20)
        ),
        "the app publishes its door"
    );
    assert!(paths.ipc_port_file.is_file(), "the app stayed up");

    // Machine-readable status mirrors the core snapshot.
    let json = cli(&scratch, &["status", "--json"]);
    assert!(
        json.status.success(),
        "status --json succeeds: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("status --json is one JSON object");
    assert_eq!(value["phase"], "idle");
    assert_eq!(value["model"], "scribe_v3_live");
    assert!(value["live"].is_object(), "the snapshot carries live state");

    // The human form names the phase and live capability.
    let human = cli(&scratch, &["status"]);
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("phase: idle"), "{text}");
    assert!(text.contains("live state:"), "{text}");

    // `quit` asks the core to stop and the host exits cleanly.
    let quit = cli(&scratch, &["quit"]);
    assert!(
        quit.status.success(),
        "cli quit succeeds: {}",
        String::from_utf8_lossy(&quit.stderr)
    );
    let status = app
        .wait_exit(Duration::from_secs(10))
        .expect("the app exits after cli quit");
    assert!(status.success(), "the app exits cleanly");
    assert!(!paths.ipc_port_file.exists());
    assert!(!paths.ipc_token_file.exists());
}

#[test]
fn cli_without_a_running_app_never_launches_or_leaves_endpoints() {
    let scratch = Scratch::new();
    let paths = scratch.paths();
    for args in [
        &["start"][..],
        &["stop"][..],
        &["toggle"][..],
        &["status"][..],
        &["status", "--json"][..],
        &["quit"][..],
    ] {
        let output = cli(&scratch, args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?} exits 1 without an app: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("not running"),
            "{args:?} names the missing app: {stderr}"
        );
    }
    assert!(!paths.ipc_port_file.exists());
    assert!(!paths.ipc_token_file.exists());
    assert!(!paths.instance_lock_file.exists());
}
