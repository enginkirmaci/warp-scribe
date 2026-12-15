//! The probe's loopback door: a tiny token-authenticated NDJSON endpoint the
//! second launch talks to.
//!
//! The real core door lands with T19 (status/start/stop/quit and the CLI); for
//! T07 this proves the lifecycle seam the card asks for:
//!
//! - the primary process binds `127.0.0.1:0()` and publishes `ipc.port` and
//!   `ipc.token` (0600) under `~/.warp/scribe`;
//! - `ping` is answered by the door thread itself, so a repeated `--background`
//!   launch can detect the live instance without waking the UI;
//! - `open` is relayed to the GUI through the app event channel, so the second
//!   normal launch forwards `open` and exits without ever creating a second
//!   core.
//!
//! Dropping the door stops the accept loop and removes the endpoint files, but
//! only when they still describe this instance (a newer instance's files are
//! left alone).

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use warpui_kit_platform::door;

use crate::host::AppEvent;

/// The largest unauthenticated line the probe door reads. The handshake is a
/// short JSON object; a peer cannot make the door buffer more than this.
pub const MAX_REQUEST_LINE: usize = 4 * 1024;

/// The command vocabulary a launch may forward.
pub mod cmd {
    /// Open (or raise) the main window on the live instance.
    pub const OPEN: &str = "open";
    /// Liveness only; answered on the door thread.
    pub const PING: &str = "ping";
}

/// Where a live instance publishes its loopback endpoint, if one is running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
}

/// Read the published endpoint, or `None` when there is no complete one.
/// A port without its token (or the reverse) is not an endpoint.
pub fn endpoint_in(dir: &Path) -> Option<Endpoint> {
    let (port, token) = door::read_endpoint_in(dir)?;
    Some(Endpoint { port, token })
}

/// Forward one command to a live instance. Returns `true` only when the live
/// door answered `ok: true`; a missing endpoint, refused connection, stale
/// port file or rejected token all read as "not forwarded".
///
/// This never panics and never blocks for longer than its short network
/// timeouts: a stale endpoint must not stop a fresh primary from starting.
pub fn forward(dir: &Path, command: &str) -> bool {
    let Some(endpoint) = endpoint_in(dir) else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], endpoint.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
    let request = json!({ "token": endpoint.token, "cmd": command });
    if writeln!(stream, "{request}").is_err() || stream.flush().is_err() {
        return false;
    }
    let mut line = String::new();
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(clone) => clone,
        Err(_) => return false,
    });
    if reader.read_line(&mut line).is_err() {
        return false;
    }
    serde_json::from_str::<Value>(&line).is_ok_and(|answer| answer["ok"] == true)
}

/// The bound probe door. Dropping it stops the accept loop and removes the
/// endpoint files this instance published.
pub struct Door {
    port: u16,
    token: String,
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl Door {
    /// Bind a loopback port, publish the endpoint and accept connections on a
    /// dedicated thread.
    pub fn start(dir: PathBuf, events: Sender<AppEvent>) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let token = door::random_token();
        let stop = Arc::new(AtomicBool::new(false));

        let thread_stop = Arc::clone(&stop);
        let thread_token = token.clone();
        let accept = thread::Builder::new()
            .name("warp-scribe-door".into())
            .spawn(move || accept_loop(listener, thread_token, events, thread_stop))?;

        // Publish only after the listener is bound and the thread exists, so
        // a reader never sees an endpoint that cannot answer.
        let published = door::write_private(&door::port_file_in(&dir), &format!("{port}\n"))
            .and_then(|()| door::write_private(&door::token_file_in(&dir), &format!("{token}\n")));
        if let Err(error) = published {
            stop.store(true, Ordering::SeqCst);
            let _ = accept.join();
            return Err(error);
        }

        Ok(Self {
            port,
            token,
            dir,
            stop,
            accept: Some(accept),
        })
    }

    /// The bound loopback port, for diagnostics and probes.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop accepting, join the accept loop and remove the endpoint files.
    pub fn shutdown(mut self) {
        self.stop_and_remove();
    }

    fn stop_and_remove(&mut self) {
        if let Some(accept) = self.accept.take() {
            self.stop.store(true, Ordering::SeqCst);
            let _ = accept.join();
        }
        self.remove_endpoint();
    }

    fn remove_endpoint(&self) {
        // Only retire the files if they still describe this instance: a newer
        // instance may already have replaced them.
        if endpoint_in(&self.dir)
            .is_some_and(|current| current.port == self.port && current.token == self.token)
        {
            let _ = std::fs::remove_file(door::port_file_in(&self.dir));
            let _ = std::fs::remove_file(door::token_file_in(&self.dir));
        }
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.stop_and_remove();
    }
}

fn accept_loop(
    listener: TcpListener,
    token: String,
    events: Sender<AppEvent>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let token = token.clone();
                let events = events.clone();
                // Each connection is short-lived (one request, one answer,
                // bounded read) so a tiny probe can handle it on its own
                // thread without holding up the accept loop.
                let _ = thread::Builder::new()
                    .name("warp-scribe-door-conn".into())
                    .spawn(move || {
                        let _ = handle_connection(stream, &token, &events);
                    });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    token: &str,
    events: &Sender<AppEvent>,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2000)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(2000)));

    let mut line = String::new();
    {
        let reader = BufReader::new(stream.try_clone()?);
        let mut limited = reader.take(MAX_REQUEST_LINE as u64);
        limited.read_line(&mut line)?;
    }
    let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    let provided = request.get("token").and_then(Value::as_str).unwrap_or("");
    let command = request.get("cmd").and_then(Value::as_str).unwrap_or("");

    let answer = if !door::token_matches(provided, token) {
        json!({ "ok": false, "error": "unauthorized" })
    } else {
        match command {
            cmd::PING => json!({ "ok": true, "pong": true }),
            cmd::OPEN => {
                let delivered = events.send(AppEvent::ForwardedOpen).is_ok();
                json!({ "ok": delivered, "forwarded": cmd::OPEN })
            }
            _ => json!({ "ok": false, "error": "unknown command" }),
        }
    };
    writeln!(stream, "{answer}")?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, TryRecvError};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "warpscribe-door-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn forward_publishes_open_and_ping_stays_on_the_door_thread() {
        let dir = temp_dir("forward");
        let (tx, rx) = mpsc::channel();
        let door = Door::start(dir.clone(), tx).expect("the door binds");
        assert!(endpoint_in(&dir).is_some());

        assert!(forward(&dir, cmd::PING));
        assert!(
            matches!(rx.try_recv(), Err(TryRecvError::Empty)),
            "ping is answered without waking the UI"
        );

        assert!(forward(&dir, cmd::OPEN));
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(AppEvent::ForwardedOpen) => {}
            other => panic!("expected a forwarded open, got {other:?}"),
        }

        door.shutdown();
        assert_eq!(endpoint_in(&dir), None, "the endpoint is retired on close");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_token_is_rejected_and_forwarded_nothing() {
        let dir = temp_dir("token");
        let (tx, rx) = mpsc::channel();
        let _door = Door::start(dir.clone(), tx).expect("the door binds");
        let port = endpoint_in(&dir).expect("published").port;

        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("loopback connects");
        let request = json!({ "token": "not-the-token", "cmd": cmd::OPEN });
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["error"], "unauthorized");
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_endpoint_reads_as_not_forwarded_and_a_new_door_replaces_it() {
        let dir = temp_dir("stale");
        std::fs::create_dir_all(&dir).unwrap();
        // A dead port and a matching token: the reader sees an endpoint, the
        // connect fails, and nothing panics or blocks for long.
        door::write_private(&door::port_file_in(&dir), "1\n").unwrap();
        door::write_private(&door::token_file_in(&dir), "stale-token\n").unwrap();
        assert!(endpoint_in(&dir).is_some());
        assert!(!forward(&dir, cmd::OPEN));

        let (tx, _rx) = mpsc::channel();
        let door = Door::start(dir.clone(), tx).expect("a fresh door binds over the stale one");
        let endpoint = endpoint_in(&dir).expect("fresh endpoint");
        assert_ne!(endpoint.token, "stale-token");
        assert_eq!(endpoint.port, door.port());
        door.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_a_door_removes_only_its_own_endpoint() {
        let dir = temp_dir("drop");
        let (tx, _rx) = mpsc::channel();
        let first = Door::start(dir.clone(), tx.clone()).expect("the first door binds");
        let first_port = first.port();
        assert!(endpoint_in(&dir).is_some());

        // A second door (as a restarted instance would) replaces the endpoint;
        // dropping the first must leave the second's files alone.
        let second = Door::start(dir.clone(), tx).expect("the second door binds");
        drop(first);
        let endpoint = endpoint_in(&dir).expect("the newer endpoint survives");
        assert_eq!(endpoint.port, second.port());
        assert_ne!(endpoint.port, first_port);
        second.shutdown();
        assert_eq!(endpoint_in(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
