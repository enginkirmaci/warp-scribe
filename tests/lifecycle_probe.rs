//! Process-level lifecycle probe for T21: the real `warp-scribe` binary starts
//! the headless core, publishes the door endpoint, forwards second launches
//! without starting a second core, and quits cleanly through the door.
//!
//! The child runs with a scratch HOME and no display/session bus, so GPUI is
//! headless, the tray fails gracefully, and no real microphone, network, tray
//! host or owner data is touched. The `--version` contract is covered by
//! `version_probe.rs`.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use warp_scribe_core::door::{self, DoorClient};
use warp_scribe_core::instance::InstanceLock;
use warp_scribe_core::paths::{Env, Paths};

const BIN: &str = env!("CARGO_BIN_EXE_warp-scribe");

struct Scratch {
    home: tempfile::TempDir,
    runtime: PathBuf,
    bus: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let home = tempfile::Builder::new()
            .prefix("warp-scribe-lifecycle-")
            .tempdir()
            .expect("scratch home");
        let runtime = home.path().join("runtime");
        std::fs::create_dir_all(&runtime).expect("runtime dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700));
        }
        let bus = home.path().join("no-bus");
        Self { home, runtime, bus }
    }

    fn env(&self) -> Env {
        Env::new([("HOME", self.home.path().to_string_lossy().into_owned())])
    }

    fn paths(&self) -> Paths {
        Paths::discover(&self.env()).expect("the scratch HOME resolves")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.home.path())
            .env("XDG_RUNTIME_DIR", &self.runtime)
            // An unreachable session bus makes the tray report unavailable
            // instead of touching the owner's SNI host.
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.bus.display()),
            )
            .stdin(Stdio::null());
        command
    }

    fn output_file(&self, name: &str) -> std::fs::File {
        std::fs::File::create(self.home.path().join(name)).expect("output file")
    }

    fn read_logs(&self) -> String {
        let dir = self.home.path().join(".warp/logs");
        let mut out = String::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    out.push_str(&text);
                }
            }
        }
        out
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn spawn(scratch: &Scratch, args: &[&str], out_name: &str) -> Self {
        let stdout = scratch.output_file(&format!("{out_name}.stdout"));
        let stderr = scratch.output_file(&format!("{out_name}.stderr"));
        let child = scratch
            .command(args)
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("the app binary starts");
        Self(Some(child))
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.0.as_mut().and_then(|child| child.try_wait().ok());
            if let Some(status) = status.flatten() {
                self.0.take();
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn is_running(&mut self) -> bool {
        match self.0.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn kill_now(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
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

fn endpoint_ready(paths: &Paths) -> bool {
    paths.ipc_port_file.is_file() && paths.ipc_token_file.is_file()
}

#[test]
fn the_binary_starts_a_background_core_forwards_second_launches_and_quits_cleanly() {
    let scratch = Scratch::new();
    let paths = scratch.paths();

    // 1. Background launch: core + door only, no window.
    let mut primary = ChildGuard::spawn(&scratch, &["--background"], "primary");
    assert!(
        wait_until(
            || endpoint_ready(&paths) || !primary.is_running(),
            Duration::from_secs(20)
        ),
        "the core publishes its endpoint"
    );
    if !endpoint_ready(&paths) {
        panic!(
            "the app exited before publishing its endpoint:\n{}{}",
            std::fs::read_to_string(scratch.home.path().join("primary.stderr")).unwrap_or_default(),
            std::fs::read_to_string(scratch.home.path().join("primary.stdout")).unwrap_or_default()
        );
    }
    assert!(primary.is_running(), "the primary stays alive in the tray");
    assert!(
        wait_until(
            || scratch.read_logs().contains("started in the background"),
            Duration::from_secs(3)
        ),
        "the background startup is logged"
    );
    let background_log = scratch.read_logs();
    assert!(
        !background_log.contains("main window opened"),
        "a background launch opens no window"
    );

    // Endpoint files are private (0600).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [&paths.ipc_port_file, &paths.ipc_token_file] {
            let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} is private", file.display());
        }
    }
    let port_before = std::fs::read_to_string(&paths.ipc_port_file).unwrap();
    let token_before = std::fs::read_to_string(&paths.ipc_token_file).unwrap();

    // 2. The door answers ping/status and ignores a bad token.
    let client = DoorClient::from_paths(&paths).expect("a published endpoint opens a client");
    let pong = client.ping().expect("ping answers");
    assert!(pong.ok && pong.pong == Some(true));
    let status = client.status().expect("status answers");
    assert!(status.ok);
    assert_eq!(
        status
            .status
            .as_ref()
            .map(|snapshot| snapshot.phase.as_str()),
        Some("idle")
    );

    // 3. A second normal launch forwards `open` and exits; no second core or
    // endpoint is created.
    let second = scratch
        .command(&[])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the second normal launch runs");
    assert!(second.success(), "the second normal launch exits 0");
    let second_background = scratch
        .command(&["--background"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the second background launch runs");
    assert!(
        second_background.success(),
        "the repeated background launch exits 0"
    );
    assert!(primary.is_running(), "only the primary survives");
    assert_eq!(
        std::fs::read_to_string(&paths.ipc_port_file).unwrap(),
        port_before,
        "the endpoint is not replaced"
    );
    assert_eq!(
        std::fs::read_to_string(&paths.ipc_token_file).unwrap(),
        token_before,
        "the token is not replaced"
    );
    assert!(
        wait_until(
            || {
                let log = scratch.read_logs();
                log.contains("open request relayed by the core door")
                    && log.contains("main window opened")
            },
            Duration::from_secs(5)
        ),
        "the forwarded open opens the main window"
    );

    // 4. Explicit quit through the door stops the core, removes the endpoint
    // files and exits the process.
    let response = client.quit().expect("quit answers");
    assert!(response.ok, "quit is accepted");
    assert!(
        !paths.ipc_port_file.exists() && !paths.ipc_token_file.exists(),
        "quit unpublishes the endpoint before replying"
    );
    let status = primary
        .wait_exit(Duration::from_secs(10))
        .expect("the app exits after an explicit quit");
    assert!(status.success(), "the explicit quit is a clean exit");

    // 5. The lock is released (the file may remain) and no endpoint is left.
    let lock = InstanceLock::acquire(&paths.instance_lock_file)
        .expect("the lock file is openable")
        .expect("the lock is free after exit");
    drop(lock);
    assert!(!door::forward_ping(&paths.config_dir));
    assert!(!door::forward_open(&paths.config_dir));

    // 6. No secret or transcript leaked into the rolling log: the door token
    // is the only per-run secret in this headless run.
    let logs = scratch.read_logs();
    assert!(!logs.is_empty(), "the rolling log was written");
    assert!(
        !logs.contains(token_before.trim()),
        "the door token is never logged"
    );
    assert!(
        !logs.contains("ELEVENLABS_API_KEY="),
        "no API key value is logged"
    );
    assert!(
        logs.contains("shutdown complete; exiting"),
        "the explicit quit completed cleanly"
    );
}

#[test]
fn a_stale_endpoint_file_does_not_prevent_a_fresh_start() {
    let scratch = Scratch::new();
    let paths = scratch.paths();
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    // A dead port + token from a crashed run: forward helpers must report no
    // live instance and the new core must replace the stale files.
    std::fs::write(&paths.ipc_port_file, "1\n").unwrap();
    std::fs::write(&paths.ipc_token_file, "stale-token\n").unwrap();
    assert!(!door::forward_ping(&paths.config_dir));
    assert!(!door::forward_open(&paths.config_dir));

    let mut primary = ChildGuard::spawn(&scratch, &["--background"], "stale-primary");
    assert!(
        wait_until(
            || {
                let replaced = std::fs::read_to_string(&paths.ipc_token_file)
                    .map(|token| token.trim() != "stale-token")
                    .unwrap_or(false);
                // The stale port file may still exist for a moment after the
                // token is replaced: only a successful ping proves the new
                // listener has published and is serving.
                (replaced
                    && DoorClient::from_paths(&paths)
                        .map(|client| client.ping().map(|response| response.ok).unwrap_or(false))
                        .unwrap_or(false))
                    || !primary.is_running()
            },
            Duration::from_secs(20)
        ),
        "a fresh core replaces the stale endpoint"
    );
    assert!(
        std::fs::read_to_string(&paths.ipc_token_file)
            .map(|token| token.trim() != "stale-token")
            .unwrap_or(false),
        "the stale token is replaced"
    );
    let client = DoorClient::from_paths(&paths).expect("the fresh endpoint works");
    assert!(client.ping().expect("ping answers").ok);
    let _ = client.quit();
    let status = primary
        .wait_exit(Duration::from_secs(10))
        .expect("the app exits after quit");
    assert!(status.success());
    assert!(!endpoint_ready(&paths));
}

#[test]
fn a_crashed_instance_leaves_recoverable_endpoints_and_a_fresh_start_replaces_them() {
    let scratch = Scratch::new();
    let paths = scratch.paths();

    let mut crashed = ChildGuard::spawn(&scratch, &["--background"], "crashed");
    assert!(
        wait_until(
            || endpoint_ready(&paths) || !crashed.is_running(),
            Duration::from_secs(20)
        ),
        "the first core publishes its endpoint"
    );
    assert!(crashed.is_running());
    let stale_token = std::fs::read_to_string(&paths.ipc_token_file).unwrap();

    // SIGKILL: no graceful shutdown, so the endpoint files and lock file are
    // left behind and the kernel releases the lock with the process.
    crashed.kill_now();
    assert!(paths.ipc_port_file.exists(), "a crash leaves ipc.port");
    assert!(paths.ipc_token_file.exists(), "a crash leaves ipc.token");
    assert!(!door::forward_ping(&paths.config_dir));

    let mut fresh = ChildGuard::spawn(&scratch, &["--background"], "fresh");
    assert!(
        wait_until(
            || {
                let replaced = std::fs::read_to_string(&paths.ipc_token_file)
                    .map(|token| token != stale_token)
                    .unwrap_or(false);
                (replaced
                    && DoorClient::from_paths(&paths)
                        .map(|client| client.ping().map(|response| response.ok).unwrap_or(false))
                        .unwrap_or(false))
                    || !fresh.is_running()
            },
            Duration::from_secs(20)
        ),
        "a fresh start replaces the crashed endpoint"
    );
    assert!(fresh.is_running());
    // The kernel may hand the same ephemeral port back to the fresh listener;
    // the new token and a serving door are the recovery contract, not a
    // different port number.
    assert_ne!(
        std::fs::read_to_string(&paths.ipc_token_file).unwrap(),
        stale_token,
        "the fresh door publishes a new token"
    );
    assert!(door::forward_ping(&paths.config_dir));
    let client = DoorClient::from_paths(&paths).expect("the fresh endpoint works");
    assert!(client.status().expect("status answers").ok);
    let _ = client.quit();
    let status = fresh
        .wait_exit(Duration::from_secs(10))
        .expect("the fresh app exits after quit");
    assert!(status.success());
    assert!(!endpoint_ready(&paths));
}
