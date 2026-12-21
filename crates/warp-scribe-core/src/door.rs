//! The core's token-authenticated loopback door and its reusable client.
//!
//! The server listens on `127.0.0.1:<port>` and publishes the suite endpoint
//! names under `~/.warp/scribe`: `ipc.token` (hex, `0600`) first and then
//! `ipc.port` (`0600`), so a reader never sees a port without its token. One
//! request is one JSON line; responses are one JSON line. Requests are bounded
//! by [`MAX_REQUEST_LINE`], responses by [`MAX_RESPONSE_LINE`], connections by
//! [`MAX_CONNECTIONS`], and every socket operation and command has a timeout.
//!
//! The wire protocol is explicit: every request/response carries
//! [`PROTOCOL_VERSION`] and [`APP_IDENTITY`]. A wrong token is `unauthorized`;
//! an unknown version/command is refused with an error response while the
//! server stays up. `ping` and `status` are answered by the connection task
//! from the shared snapshot so they stay responsive while a take runs; every
//! state-changing command is serialized through the controller.
//!
//! [`DoorClient`] is a blocking std-only client so the CLI and a second launch
//! can link the core without a runtime or GPUI. The old `/scribe` addon is not
//! involved here.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(test)]
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream as TokioTcpStream};
use tokio::sync::{mpsc, oneshot};

use crate::paths::{Paths, write_private_atomic};
use crate::session::{Phase, Snapshot as SessionSnapshot};

pub use crate::media::HeldPlayerSummary;
use crate::settings::{SettingsSnapshot, WindowBox};

pub const PROTOCOL_VERSION: u32 = 1;
pub const APP_IDENTITY: &str = "warp-scribe";
pub const PORT_FILE: &str = "ipc.port";
pub const TOKEN_FILE: &str = "ipc.token";

/// Socket connect/read/write budget for one client request.
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);
/// Read/write budget on the server side for one connection.
pub const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a connection waits for the controller's answer to a queued command.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the quit handler waits for the connection task to write its reply.
pub const QUIT_REPLY_TIMEOUT: Duration = Duration::from_millis(500);
/// A second launch / repeated background launch must fail fast when a stale
/// endpoint names a non-speaking listener; the generic client default stays
/// large enough for slow `start`/`quit` commands.
pub const FORWARD_TIMEOUT: Duration = Duration::from_millis(750);
/// Largest request line (bytes) the server will read before rejecting it.
pub const MAX_REQUEST_LINE: usize = 64 * 1024;
/// Largest response line (bytes) the client will read.
pub const MAX_RESPONSE_LINE: usize = 8 * 1024 * 1024;
/// Concurrent connections; excess connections are closed immediately.
pub const MAX_CONNECTIONS: usize = 32;

/// The endpoint published by a live core. Its `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Endpoint")
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Read the complete endpoint from `dir`, or `None` if either file is missing,
/// empty or malformed. A port without its token (or the reverse) is not an
/// endpoint.
pub fn endpoint_in(dir: &Path) -> Option<Endpoint> {
    let port_text = fs::read_to_string(dir.join(PORT_FILE)).ok()?;
    let port: u16 = port_text.trim().parse().ok()?;
    if port == 0 {
        return None;
    }
    let token = fs::read_to_string(dir.join(TOKEN_FILE))
        .ok()?
        .trim()
        .to_string();
    if token.is_empty() {
        return None;
    }
    Some(Endpoint { port, token })
}

/// Read the endpoint published under the app's data folder.
pub fn endpoint(paths: &Paths) -> Option<Endpoint> {
    endpoint_in(&paths.config_dir)
}

/// Publish the endpoint in the required order: token first, port last. Both
/// files are atomic private writes (`0600`, parent `0700`). If the port write
/// fails, the token this call wrote is removed again so a half-publication
/// never looks complete.
pub fn publish_endpoint_in(dir: &Path, port: u16, token: &str) -> io::Result<()> {
    write_private_atomic(&dir.join(TOKEN_FILE), format!("{token}\n").as_bytes())?;
    if let Err(error) = write_private_atomic(&dir.join(PORT_FILE), format!("{port}\n").as_bytes()) {
        if fs::read_to_string(dir.join(TOKEN_FILE))
            .ok()
            .is_some_and(|current| current.trim() == token)
        {
            let _ = fs::remove_file(dir.join(TOKEN_FILE));
        }
        return Err(error);
    }
    Ok(())
}

/// Retire the endpoint files only when they still describe this instance: a
/// newer instance's publication is left alone. Port is removed before token.
pub fn unpublish_endpoint_in(dir: &Path, port: u16, token: &str) {
    if endpoint_in(dir).is_some_and(|current| current.port == port && current.token == token) {
        let _ = fs::remove_file(dir.join(PORT_FILE));
        let _ = fs::remove_file(dir.join(TOKEN_FILE));
    }
}

fn hex_token(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A fresh 32-byte cryptographically random hex token for one core run. A
/// token left in a stale file by a crashed run grants nothing. There is no
/// timestamp/xorshift fallback: if the operating system CSPRNG cannot answer,
/// the caller must fail startup instead of publishing a predictable bearer.
#[cfg(unix)]
pub fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex_token(&bytes))
}

/// Windows uses the OS-provided BCrypt system-preferred CSPRNG. Failure is
/// returned to the startup path, which refuses to publish the bearer endpoint.
#[cfg(windows)]
pub fn random_token() -> io::Result<String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };

    let mut bytes = [0u8; 32];
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if !status.is_ok() {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed: {status:?}"
        )));
    }
    Ok(hex_token(&bytes))
}

/// Length-checked, byte-folded comparison: no early exit on content, so the
/// auth response carries no prefix timing information about the token.
pub fn token_matches(provided: &str, expected: &str) -> bool {
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    if provided.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in provided.iter().zip(expected.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Ping,
    Status,
    Start,
    Stop,
    Toggle,
    Quit,
    Open,
    SettingsGet,
    SettingsSet,
    RetryLast,
    MediaResume,
    HistoryClear,
    PasteLast,
    WindowBox,
    /// Internal host command: abort a local Whisper finalisation. It is not
    /// part of the public door/CLI vocabulary (`ALL` omits it).
    CancelTranscription,
    /// Internal host command: abort an overlay-mode take that is still
    /// dictating, without transcribing or copying it. Also omitted from `ALL`.
    CancelDictation,
}

impl Command {
    pub const ALL: [Command; 14] = [
        Self::Ping,
        Self::Status,
        Self::Start,
        Self::Stop,
        Self::Toggle,
        Self::Quit,
        Self::Open,
        Self::SettingsGet,
        Self::SettingsSet,
        Self::RetryLast,
        Self::MediaResume,
        Self::HistoryClear,
        Self::PasteLast,
        Self::WindowBox,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::Status => "status",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Toggle => "toggle",
            Self::Quit => "quit",
            Self::Open => "open",
            Self::SettingsGet => "settings_get",
            Self::SettingsSet => "settings_set",
            Self::RetryLast => "retry_last",
            Self::MediaResume => "media_resume",
            Self::HistoryClear => "history_clear",
            Self::PasteLast => "paste_last",
            Self::WindowBox => "window_box",
            Self::CancelTranscription => "cancel_transcription",
            Self::CancelDictation => "cancel_dictation",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|command| command.as_str() == value)
    }
}

impl std::fmt::Display for Command {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The client request frame. The server parses explicit fields from JSON so it
/// can name an unknown version/app/command without dropping the connection
/// loop. Its `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    pub app: String,
    pub token: String,
    pub command: Command,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<BTreeMap<String, String>>,
    /// Optional history entry id for `paste_last`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Whether `history_clear` may actually clear; a false/missing value asks
    /// only for the current entry count.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm: bool,
    /// The window box for `window_box`; `None` clears the saved box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_box: Option<WindowBox>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl std::fmt::Debug for Request {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Request")
            .field("version", &self.version)
            .field("app", &self.app)
            .field("token", &"<redacted>")
            .field("command", &self.command)
            .field("settings", &self.settings)
            .field("id", &self.id)
            .field("confirm", &self.confirm)
            .field("window_box", &self.window_box)
            .finish()
    }
}

impl Request {
    pub fn new(token: impl Into<String>, command: Command) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            token: token.into(),
            command,
            settings: None,
            id: None,
            confirm: false,
            window_box: None,
        }
    }

    pub fn settings_set(token: impl Into<String>, settings: BTreeMap<String, String>) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            token: token.into(),
            command: Command::SettingsSet,
            settings: Some(settings),
            id: None,
            confirm: false,
            window_box: None,
        }
    }

    /// Ask for the history entry count (`confirm = false`) or clear it
    /// (`confirm = true`) through the running core.
    pub fn history_clear(token: impl Into<String>, confirm: bool) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            token: token.into(),
            command: Command::HistoryClear,
            settings: None,
            id: None,
            confirm,
            window_box: None,
        }
    }

    /// Re-paste the newest history entry, or the selected `id`, through the
    /// core's target-verified paste helper.
    pub fn paste_last(token: impl Into<String>, id: Option<&str>) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            token: token.into(),
            command: Command::PasteLast,
            settings: None,
            id: id.map(str::to_string),
            confirm: false,
            window_box: None,
        }
    }

    /// Update/clear the saved main-window box through the running controller.
    pub fn set_window_box(token: impl Into<String>, window_box: Option<WindowBox>) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            token: token.into(),
            command: Command::WindowBox,
            settings: None,
            id: None,
            confirm: false,
            window_box,
        }
    }
}

/// The door's live capability/fallback state. It is injected by the host (or
/// left at the safe default) and never contains a key or transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveStatus {
    pub addon_loaded: bool,
    pub probe_ok: bool,
    pub fallback_reason: Option<String>,
}

/// The status shape the CLI/UI read: old contract fields plus the live state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub phase: String,
    pub elapsed_ms: u64,
    pub phase_elapsed_ms: u64,
    pub model: String,
    pub last_error: Option<String>,
    pub last_transcript: Option<String>,
    pub spool: Option<String>,
    #[serde(default)]
    pub live: LiveStatus,
    /// Last completed stop outcome, stable strings: `committed`, `copied` or
    /// `nothing` (from `inject::StopOutcome`). Absent before any completion and
    /// cleared when a new take starts or fails/cancels.
    #[serde(default)]
    pub last_outcome: Option<String>,
    /// True when a finalised failed WAV exists for `RetryLast`.
    #[serde(default)]
    pub retry_available: bool,
    /// Players currently held by the MPRIS media driver (identity + mode).
    #[serde(default)]
    pub held_players: Vec<HeldPlayerSummary>,
}

impl StatusSnapshot {
    pub fn new(snapshot: &SessionSnapshot, live: &LiveStatus) -> Self {
        Self {
            phase: snapshot.phase.as_str().to_string(),
            elapsed_ms: duration_ms(snapshot.elapsed),
            phase_elapsed_ms: duration_ms(snapshot.phase_elapsed),
            model: snapshot.model.clone(),
            last_error: snapshot.last_error.clone(),
            last_transcript: snapshot.last_transcript.clone(),
            spool: snapshot
                .spool
                .as_ref()
                .map(|path| path.display().to_string()),
            live: live.clone(),
            last_outcome: None,
            retry_available: false,
            held_players: Vec::new(),
        }
    }

    /// The session phase as the enum (the wire form stays a snake_case string).
    pub fn phase(&self) -> Phase {
        match self.phase.as_str() {
            "connecting" => Phase::Connecting,
            "recording" => Phase::Recording,
            "finalising" => Phase::Finalising,
            "error" => Phase::Error,
            _ => Phase::Idle,
        }
    }

    pub fn elapsed(&self) -> Duration {
        Duration::from_millis(self.elapsed_ms)
    }

    pub fn phase_elapsed(&self) -> Duration {
        Duration::from_millis(self.phase_elapsed_ms)
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// One door answer. `version` and `app` are always present; every optional
/// payload is omitted when absent. No field ever carries an API key, and
/// `last_transcript` is the intentional status field (not an error/log).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub app: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pong: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The current history entry count for `history_clear` (also present on
    /// a confirmed clear as 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_entries: Option<usize>,
    /// The history re-paste outcome: `"committed"` or `"copied"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_outcome: Option<String>,
}

impl Response {
    fn base(ok: bool) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            ok,
            error: None,
            status: None,
            settings: None,
            pong: None,
            note: None,
            history_entries: None,
            paste_outcome: None,
        }
    }

    pub fn ok(status: StatusSnapshot) -> Self {
        Self {
            status: Some(status),
            ..Self::base(true)
        }
    }

    pub fn pong() -> Self {
        Self {
            pong: Some(true),
            ..Self::base(true)
        }
    }

    pub fn settings(settings: SettingsSnapshot, note: Option<String>) -> Self {
        Self {
            settings: Some(settings),
            note,
            ..Self::base(true)
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            error: Some(message.into()),
            ..Self::base(false)
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn with_history_entries(mut self, count: usize) -> Self {
        self.history_entries = Some(count);
        self
    }

    pub fn with_paste_outcome(mut self, outcome: impl Into<String>) -> Self {
        self.paste_outcome = Some(outcome.into());
        self
    }
}

/// The thread-safe status cache: the controller writes snapshots here and the
/// door answers `status` (and the host's 40 ms pump reads `snapshot`) without
/// waiting on the core loop. Elapsed time is extrapolated from the last update
/// only while Connecting/Recording/Finalising; Idle/Error keep the captured
/// values. The `live` addon state is injected by the host probe and is not
/// refreshed by this cache itself.
#[derive(Debug)]
pub struct StatusCache {
    inner: Mutex<StatusCacheInner>,
}

#[derive(Debug)]
struct StatusCacheInner {
    snapshot: SessionSnapshot,
    updated_at: Instant,
    live: LiveStatus,
    last_outcome: Option<String>,
    retry_available: bool,
    held_players: Vec<HeldPlayerSummary>,
}

impl StatusCache {
    pub fn new(live: LiveStatus, snapshot: &SessionSnapshot) -> Self {
        Self {
            inner: Mutex::new(StatusCacheInner {
                snapshot: snapshot.clone(),
                updated_at: Instant::now(),
                live,
                last_outcome: None,
                retry_available: false,
                held_players: Vec::new(),
            }),
        }
    }

    pub fn update(&self, snapshot: &SessionSnapshot) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.snapshot = snapshot.clone();
        inner.updated_at = Instant::now();
    }

    pub fn set_live(&self, live: LiveStatus) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .live = live;
    }

    pub fn live(&self) -> LiveStatus {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .live
            .clone()
    }

    pub fn set_last_outcome(&self, outcome: Option<String>) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last_outcome = outcome;
    }

    pub fn set_retry_available(&self, available: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retry_available = available;
    }

    pub fn retry_available(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retry_available
    }

    pub fn last_outcome(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last_outcome
            .clone()
    }

    pub fn set_held_players(&self, players: Vec<HeldPlayerSummary>) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .held_players = players;
    }

    pub fn held_players(&self) -> Vec<HeldPlayerSummary> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .held_players
            .clone()
    }

    pub fn snapshot(&self) -> StatusSnapshot {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut snapshot = inner.snapshot.clone();
        if matches!(
            snapshot.phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        ) {
            let age = inner.updated_at.elapsed();
            snapshot.elapsed = snapshot.elapsed.saturating_add(age);
            snapshot.phase_elapsed = snapshot.phase_elapsed.saturating_add(age);
        }
        let mut status = StatusSnapshot::new(&snapshot, &inner.live);
        status.last_outcome = inner.last_outcome.clone();
        status.retry_available = inner.retry_available;
        status.held_players = inner.held_players.clone();
        status
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DoorError {
    #[error("Warp Scribe is not running")]
    NotRunning,
    #[error("cannot reach the Warp Scribe door: {0}")]
    Connect(String),
    #[error("door protocol error: {0}")]
    Protocol(String),
    #[error("the Warp Scribe door rejected the request: {0}")]
    Rejected(String),
}

/// A blocking client for the loopback door. It is plain std so the CLI and a
/// second launch can use it without a runtime or GPUI. Its `Debug` redacts the
/// endpoint token.
#[derive(Clone)]
pub struct DoorClient {
    endpoint: Endpoint,
    timeout: Duration,
}

impl std::fmt::Debug for DoorClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DoorClient")
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl DoorClient {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            timeout: CLIENT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Read the published endpoint and build a client; a missing/stale pair is
    /// [`DoorError::NotRunning`].
    pub fn from_dir(dir: &Path) -> Result<Self, DoorError> {
        let endpoint = endpoint_in(dir).ok_or(DoorError::NotRunning)?;
        Ok(Self::new(endpoint))
    }

    pub fn from_paths(paths: &Paths) -> Result<Self, DoorError> {
        Self::from_dir(&paths.config_dir)
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Send one request and read one bounded response line. A server-side
    /// `ok: false` is a normal [`Response`]; transport/protocol failures are
    /// [`DoorError`]s.
    pub fn request(
        &self,
        command: Command,
        settings: Option<BTreeMap<String, String>>,
    ) -> Result<Response, DoorError> {
        self.request_with(command, settings, None, false)
    }

    /// Send one command with the optional history-re-paste id or
    /// history-clear confirmation payload. Public commands have typed helpers
    /// below; this keeps the wire fields explicit for tests and UI adapters.
    pub fn request_with(
        &self,
        command: Command,
        settings: Option<BTreeMap<String, String>>,
        id: Option<String>,
        confirm: bool,
    ) -> Result<Response, DoorError> {
        self.request_with_window_box(command, settings, id, confirm, None)
    }

    fn request_with_window_box(
        &self,
        command: Command,
        settings: Option<BTreeMap<String, String>>,
        id: Option<String>,
        confirm: bool,
        window_box: Option<WindowBox>,
    ) -> Result<Response, DoorError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.endpoint.port));
        let mut stream =
            TcpStream::connect_timeout(&addr, self.timeout.min(Duration::from_secs(2)))
                .map_err(map_connect_error)?;
        stream
            .set_read_timeout(Some(self.timeout))
            .map_err(|error| DoorError::Connect(error.to_string()))?;
        stream
            .set_write_timeout(Some(self.timeout))
            .map_err(|error| DoorError::Connect(error.to_string()))?;

        let request = Request {
            version: PROTOCOL_VERSION,
            app: APP_IDENTITY.to_string(),
            token: self.endpoint.token.clone(),
            command,
            settings,
            id,
            confirm,
            window_box,
        };
        let mut line = serde_json::to_string(&request)
            .map_err(|error| DoorError::Protocol(format!("cannot encode the request: {error}")))?;
        line.push('\n');
        stream.write_all(line.as_bytes()).map_err(map_io_error)?;
        stream.flush().map_err(map_io_error)?;

        let mut reader = io::BufReader::new(stream.take((MAX_RESPONSE_LINE + 1) as u64));
        let mut response_line = String::new();
        reader
            .read_line(&mut response_line)
            .map_err(map_read_error)?;
        if response_line.len() > MAX_RESPONSE_LINE {
            return Err(DoorError::Protocol(
                "the door response exceeded the line limit".to_string(),
            ));
        }
        if response_line.trim().is_empty() {
            return Err(DoorError::Protocol(
                "the door closed without a reply".to_string(),
            ));
        }
        let response: Response = serde_json::from_str(response_line.trim())
            .map_err(|error| DoorError::Protocol(format!("invalid door response: {error}")))?;
        if response.version != PROTOCOL_VERSION {
            return Err(DoorError::Protocol(format!(
                "the door speaks protocol version {}, expected {PROTOCOL_VERSION}",
                response.version
            )));
        }
        if response.app != APP_IDENTITY {
            return Err(DoorError::Protocol(format!(
                "the door belongs to `{}`, expected {APP_IDENTITY}",
                response.app
            )));
        }
        Ok(response)
    }

    pub fn ping(&self) -> Result<Response, DoorError> {
        self.request(Command::Ping, None)
    }

    pub fn status(&self) -> Result<Response, DoorError> {
        self.request(Command::Status, None)
    }

    pub fn start(&self) -> Result<Response, DoorError> {
        self.request(Command::Start, None)
    }

    pub fn stop(&self) -> Result<Response, DoorError> {
        self.request(Command::Stop, None)
    }

    pub fn toggle(&self) -> Result<Response, DoorError> {
        self.request(Command::Toggle, None)
    }

    pub fn quit(&self) -> Result<Response, DoorError> {
        self.request(Command::Quit, None)
    }

    pub fn open(&self) -> Result<Response, DoorError> {
        self.request(Command::Open, None)
    }

    pub fn settings_get(&self) -> Result<Response, DoorError> {
        self.request(Command::SettingsGet, None)
    }

    pub fn settings_set(&self, changes: BTreeMap<String, String>) -> Result<Response, DoorError> {
        self.request(Command::SettingsSet, Some(changes))
    }

    /// Retry the newest failed recording through the running controller.
    pub fn retry_last(&self) -> Result<Response, DoorError> {
        self.request(Command::RetryLast, None)
    }

    /// Resume media held by the running controller immediately.
    pub fn media_resume(&self) -> Result<Response, DoorError> {
        self.request(Command::MediaResume, None)
    }

    /// Ask the running core to count (`confirm = false`) or clear
    /// (`confirm = true`) history. The count is in
    /// [`Response::history_entries`].
    pub fn history_clear(&self, confirm: bool) -> Result<Response, DoorError> {
        self.request_with(Command::HistoryClear, None, None, confirm)
    }

    /// Re-paste the newest history entry, or the selected `id`, through the
    /// running core. The outcome is in [`Response::paste_outcome`] and the
    /// safe message in [`Response::note`].
    pub fn paste_last(&self, id: Option<&str>) -> Result<Response, DoorError> {
        self.request_with(Command::PasteLast, None, id.map(str::to_string), false)
    }

    /// Update or clear the saved main-window box through the running core.
    pub fn set_window_box(&self, window_box: Option<WindowBox>) -> Result<Response, DoorError> {
        self.request_with_window_box(Command::WindowBox, None, None, false, window_box)
    }
}

fn map_connect_error(error: io::Error) -> DoorError {
    match error.kind() {
        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound => DoorError::NotRunning,
        // Winsock reports a refused/stale loopback endpoint as WSAETIMEDOUT
        // from connect_timeout; it means no door is listening, not a slow
        // running app. Read timeouts stay protocol errors in map_read_error.
        #[cfg(windows)]
        io::ErrorKind::TimedOut => DoorError::NotRunning,
        _ => DoorError::Connect(error.to_string()),
    }
}

fn map_io_error(error: io::Error) -> DoorError {
    match error.kind() {
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::NotFound => DoorError::NotRunning,
        _ => DoorError::Connect(error.to_string()),
    }
}

fn map_read_error(error: io::Error) -> DoorError {
    match error.kind() {
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset => {
            DoorError::Protocol("the door closed without a complete reply".to_string())
        }
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            DoorError::Protocol("the door did not answer in time".to_string())
        }
        _ => DoorError::Protocol(error.to_string()),
    }
}

/// Forward one command to a live instance and return whether it answered
/// `ok: true`. Used by a second launch (`open`) and the repeated-background
/// probe (`ping`); missing/stale endpoints read as `false` and never block for
/// longer than the client timeout.
pub fn forward(dir: &Path, command: Command) -> bool {
    let Ok(client) = DoorClient::from_dir(dir) else {
        return false;
    };
    client
        .with_timeout(FORWARD_TIMEOUT)
        .request(command, None)
        .is_ok_and(|response| response.ok)
}

/// A convenience for a second normal launch: forward `open`.
pub fn forward_open(dir: &Path) -> bool {
    forward(dir, Command::Open)
}

/// Forward `open` with the normal client timeout, for the second-launch
/// retry after an `AlreadyRunning` race: the live controller may be busy in a
/// slow `start`/`stop` for several seconds and cannot answer within the short
/// stale-endpoint probe budget.
pub fn forward_open_wait(dir: &Path) -> bool {
    let Ok(client) = DoorClient::from_dir(dir) else {
        return false;
    };
    client
        .with_timeout(CLIENT_TIMEOUT)
        .request(Command::Open, None)
        .is_ok_and(|response| response.ok)
}

/// A convenience for a repeated `--background` launch: forward `ping`.
pub fn forward_ping(dir: &Path) -> bool {
    forward(dir, Command::Ping)
}

// ---------------------------------------------------------------------------
// Server side (uses the tokio runtime owned by the controller thread)
// ---------------------------------------------------------------------------

pub(crate) struct DoorCommand {
    pub command: Command,
    pub settings: Option<BTreeMap<String, String>>,
    pub id: Option<String>,
    pub confirm: bool,
    pub window_box: Option<WindowBox>,
    pub reply: oneshot::Sender<Response>,
    /// The connection task signals this after writing the reply; the quit
    /// handler waits for it before tearing the runtime down.
    pub finished: oneshot::Receiver<()>,
}

#[derive(Clone)]
pub(crate) struct DoorState {
    pub token: String,
    pub cache: Arc<StatusCache>,
    pub commands: mpsc::Sender<DoorCommand>,
    pub active: Arc<AtomicUsize>,
}

/// Spawn the accept loop on the current runtime. One task per connection, at
/// most [`MAX_CONNECTIONS`] at once; excess peers are dropped.
pub(crate) fn spawn_accept_loop(
    listener: TcpListener,
    state: DoorState,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    if state.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        state.active.fetch_sub(1, Ordering::SeqCst);
                        drop(stream);
                        continue;
                    }
                    let state = state.clone();
                    tokio::spawn(async move {
                        struct ActiveGuard(Arc<AtomicUsize>);
                        impl Drop for ActiveGuard {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                        let _guard = ActiveGuard(state.active.clone());
                        let _ = handle_connection(stream, state).await;
                    });
                }
                Err(error) => {
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                    ) {
                        continue;
                    }
                    break;
                }
            }
        }
    })
}

async fn handle_connection(mut stream: TokioTcpStream, state: DoorState) -> io::Result<()> {
    let mut raw = Vec::with_capacity(512);
    match tokio::time::timeout(IO_TIMEOUT, read_bounded_line(&mut stream, &mut raw)).await {
        Err(_) => return Ok(()),
        Ok(Err(error)) => return Err(error),
        Ok(Ok(())) => {}
    }
    if raw.is_empty() {
        return Ok(());
    }
    if raw.len() > MAX_REQUEST_LINE {
        return write_response(&mut stream, &Response::error("request line too long"), None).await;
    }
    let text = match std::str::from_utf8(&raw) {
        Ok(text) => text.trim(),
        Err(_) => {
            return write_response(
                &mut stream,
                &Response::error("invalid request: not UTF-8"),
                None,
            )
            .await;
        }
    };
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => {
            return write_response(
                &mut stream,
                &Response::error("invalid request: not JSON"),
                None,
            )
            .await;
        }
    };
    let Some(object) = value.as_object() else {
        return write_response(
            &mut stream,
            &Response::error("invalid request: expected a JSON object"),
            None,
        )
        .await;
    };

    // Authenticate before anything else.
    let provided = object
        .get("token")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if !token_matches(provided, &state.token) {
        return write_response(&mut stream, &Response::error("unauthorized"), None).await;
    }

    let version = object.get("version").and_then(|value| value.as_u64());
    if version != Some(u64::from(PROTOCOL_VERSION)) {
        let message = match version {
            Some(found) => {
                format!("unsupported protocol version {found}; expected {PROTOCOL_VERSION}")
            }
            None => "invalid request: missing version".to_string(),
        };
        return write_response(&mut stream, &Response::error(message), None).await;
    }
    let app = object
        .get("app")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if app != APP_IDENTITY {
        let message = if app.is_empty() {
            "invalid request: missing app identity".to_string()
        } else {
            format!(
                "unexpected app identity `{}`; expected {APP_IDENTITY}",
                truncate_text(app, 64)
            )
        };
        return write_response(&mut stream, &Response::error(message), None).await;
    }
    let Some(command_text) = object.get("command").and_then(|value| value.as_str()) else {
        return write_response(
            &mut stream,
            &Response::error("invalid request: missing command"),
            None,
        )
        .await;
    };
    let Some(command) = Command::parse(command_text) else {
        return write_response(
            &mut stream,
            &Response::error(format!(
                "unknown command `{}`",
                truncate_text(command_text, 64)
            )),
            None,
        )
        .await;
    };

    let mut settings: Option<BTreeMap<String, String>> = None;
    if command == Command::SettingsSet {
        let Some(object) = object.get("settings").and_then(|value| value.as_object()) else {
            return write_response(
                &mut stream,
                &Response::error("settings_set needs a settings object"),
                None,
            )
            .await;
        };
        let mut changes = BTreeMap::new();
        for (key, value) in object {
            let Some(value) = value.as_str() else {
                return write_response(
                    &mut stream,
                    &Response::error("settings_set values must be strings"),
                    None,
                )
                .await;
            };
            changes.insert(key.clone(), value.to_string());
        }
        settings = Some(changes);
    }

    let mut id: Option<String> = None;
    let mut confirm = false;
    let mut window_box: Option<WindowBox> = None;
    match command {
        Command::PasteLast => match object.get("id") {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) => {
                if value.trim().is_empty() {
                    return write_response(
                        &mut stream,
                        &Response::error("paste_last id cannot be empty"),
                        None,
                    )
                    .await;
                }
                id = Some(value.clone());
            }
            Some(_) => {
                return write_response(
                    &mut stream,
                    &Response::error("paste_last id must be a string"),
                    None,
                )
                .await;
            }
        },
        Command::HistoryClear => match object.get("confirm") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(value)) => confirm = *value,
            Some(_) => {
                return write_response(
                    &mut stream,
                    &Response::error("history_clear confirm must be a boolean"),
                    None,
                )
                .await;
            }
        },
        Command::WindowBox => match object.get("window_box") {
            None | Some(Value::Null) => {}
            Some(value) => match serde_json::from_value::<WindowBox>(value.clone()) {
                Ok(box_) => window_box = Some(box_),
                Err(_) => {
                    return write_response(
                        &mut stream,
                        &Response::error(
                            "window_box must be an object with x, y, w and h integers",
                        ),
                        None,
                    )
                    .await;
                }
            },
        },
        _ => {}
    }

    match command {
        Command::Ping => write_response(&mut stream, &Response::pong(), None).await,
        Command::Status => {
            write_response(&mut stream, &Response::ok(state.cache.snapshot()), None).await
        }
        Command::Start
        | Command::Stop
        | Command::Toggle
        | Command::Open
        | Command::Quit
        | Command::SettingsGet
        | Command::SettingsSet
        | Command::RetryLast
        | Command::MediaResume
        | Command::HistoryClear
        | Command::PasteLast
        | Command::WindowBox
        | Command::CancelTranscription
        | Command::CancelDictation => {
            let (reply_tx, reply_rx) = oneshot::channel();
            let (finished_tx, finished_rx) = oneshot::channel();
            if state
                .commands
                .send(DoorCommand {
                    command,
                    settings,
                    id,
                    confirm,
                    window_box,
                    reply: reply_tx,
                    finished: finished_rx,
                })
                .await
                .is_err()
            {
                return write_response(
                    &mut stream,
                    &Response::error("the Warp Scribe core is shutting down"),
                    None,
                )
                .await;
            }
            let response = match tokio::time::timeout(COMMAND_TIMEOUT, reply_rx).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => Response::error("the Warp Scribe core did not answer"),
                Err(_) => Response::error("the Warp Scribe core did not answer in time"),
            };
            write_response(&mut stream, &response, Some(finished_tx)).await
        }
    }
}

async fn read_bounded_line(stream: &mut TokioTcpStream, out: &mut Vec<u8>) -> io::Result<()> {
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        if let Some(position) = chunk[..read].iter().position(|byte| *byte == b'\n') {
            out.extend_from_slice(&chunk[..position]);
            return Ok(());
        }
        out.extend_from_slice(&chunk[..read]);
        if out.len() > MAX_REQUEST_LINE {
            return Ok(());
        }
    }
}

async fn write_response(
    stream: &mut TokioTcpStream,
    response: &Response,
    finished: Option<oneshot::Sender<()>>,
) -> io::Result<()> {
    let mut line =
        serde_json::to_string(response).map_err(|error| io::Error::other(error.to_string()))?;
    line.push('\n');
    let write = async {
        stream.write_all(line.as_bytes()).await?;
        stream.flush().await
    };
    let result = match tokio::time::timeout(IO_TIMEOUT, write).await {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "door reply write timed out",
        )),
    };
    if let Some(finished) = finished {
        let _ = finished.send(());
    }
    result
}

fn truncate_text(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

/// A bounded event queue for the host adapter (the 40 ms pump drains it).
#[derive(Debug, Default)]
pub struct HostEventQueue {
    inner: Mutex<VecDeque<HostEvent>>,
}

impl HostEventQueue {
    pub fn push(&self, event: HostEvent) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.len() >= 256 {
            inner.pop_front();
        }
        inner.push_back(event);
    }

    pub fn drain(&self) -> Vec<HostEvent> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.drain(..).collect()
    }
}

/// A host-relayed event: door `open`/`quit`, a status change or a settings
/// change. Status events never contain a key; `last_transcript` is the
/// intentional status field, and settings snapshots only report key presence.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Open,
    Quit,
    Status(StatusSnapshot),
    Settings(SettingsSnapshot),
}

/// A host-level request relayed by the core: a second launch's `open`, or the
/// explicit `quit` asking the host to leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRequest {
    Open,
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn token_compare_rejects_mismatches_by_length_and_content() {
        let token = "aabbccdd";
        assert!(token_matches(token, token));
        assert!(!token_matches("aabbccde", token));
        assert!(!token_matches("aabbccd", token));
        assert!(!token_matches("", token));
        assert!(token_matches("", ""));
    }

    #[test]
    fn token_carriers_redact_debug_output() {
        let token = "super-secret-token";
        let endpoint = Endpoint {
            port: 1234,
            token: token.to_string(),
        };
        let request = Request::new(token, Command::Status);
        let client = DoorClient::new(endpoint.clone());
        for debug in [
            format!("{endpoint:?}"),
            format!("{request:?}"),
            format!("{client:?}"),
        ] {
            assert!(debug.contains("<redacted>"), "{debug}");
            assert!(!debug.contains(token), "{debug}");
        }
    }

    #[test]
    fn tokens_are_long_random_hex() {
        let first = random_token().expect("the OS CSPRNG must answer");
        let second = random_token().expect("the OS CSPRNG must answer");
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn status_snapshot_is_versioned_and_has_live_fields() {
        let snapshot = SessionSnapshot {
            phase: Phase::Recording,
            elapsed: Duration::from_millis(1234),
            phase_elapsed: Duration::from_millis(234),
            model: "scribe_v3_live".to_string(),
            last_error: None,
            last_transcript: Some("merhaba".to_string()),
            spool: Some(PathBuf::from("/tmp/take.wav")),
        };
        let live = LiveStatus {
            addon_loaded: true,
            probe_ok: true,
            fallback_reason: None,
        };
        let status = StatusSnapshot::new(&snapshot, &live);
        assert_eq!(status.phase, "recording");
        assert_eq!(status.phase(), Phase::Recording);
        assert_eq!(status.elapsed_ms, 1234);
        assert_eq!(status.elapsed(), Duration::from_millis(1234));
        assert_eq!(status.spool.as_deref(), Some("/tmp/take.wav"));

        let json = serde_json::to_string(&Response::ok(status)).unwrap();
        let parsed: Response = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.version, PROTOCOL_VERSION);
        assert_eq!(parsed.app, APP_IDENTITY);
        assert!(parsed.ok);
        assert!(parsed.status.unwrap().live.addon_loaded);
    }

    #[test]
    fn request_round_trips_settings_and_identity() {
        let mut changes = BTreeMap::new();
        changes.insert("tones".to_string(), "false".to_string());
        let request = Request::settings_set("tok", changes);
        let json = serde_json::to_string(&request).unwrap();
        let parsed: Request = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.version, PROTOCOL_VERSION);
        assert_eq!(parsed.app, APP_IDENTITY);
        assert_eq!(parsed.command, Command::SettingsSet);
        assert_eq!(parsed.settings.unwrap()["tones"], "false");

        let plain = Request::new("tok", Command::Toggle);
        let value = serde_json::to_value(&plain).unwrap();
        assert_eq!(value["command"], "toggle");
        assert_eq!(value["version"], 1);
        assert_eq!(value["app"], "warp-scribe");
    }

    #[test]
    fn endpoint_roundtrips_and_requires_both_files() {
        let dir = std::env::temp_dir().join(format!(
            "warp-scribe-door-endpoint-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(endpoint_in(&dir), None);

        publish_endpoint_in(&dir, 59991, "tok").unwrap();
        assert_eq!(
            endpoint_in(&dir),
            Some(Endpoint {
                port: 59991,
                token: "tok".to_string()
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dir.join(PORT_FILE))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(dir.join(TOKEN_FILE))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        unpublish_endpoint_in(&dir, 1, "other");
        assert!(
            endpoint_in(&dir).is_some(),
            "another instance's endpoint stays"
        );
        unpublish_endpoint_in(&dir, 59991, "tok");
        assert_eq!(endpoint_in(&dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_status_cache_extrapolates_active_elapsed_time() {
        let snapshot = SessionSnapshot {
            phase: Phase::Recording,
            elapsed: Duration::from_millis(100),
            phase_elapsed: Duration::from_millis(50),
            model: "scribe_v3_live".to_string(),
            last_error: None,
            last_transcript: None,
            spool: None,
        };
        let cache = StatusCache::new(LiveStatus::default(), &snapshot);
        let first = cache.snapshot();
        std::thread::sleep(Duration::from_millis(20));
        let second = cache.snapshot();
        assert!(second.elapsed_ms >= first.elapsed_ms);
        assert!(
            second.elapsed_ms >= 115,
            "elapsed should grow while recording"
        );
        assert!(second.phase_elapsed_ms >= first.phase_elapsed_ms);
        cache.set_live(LiveStatus {
            addon_loaded: true,
            probe_ok: true,
            fallback_reason: None,
        });
        assert!(cache.snapshot().live.addon_loaded);
    }
}
