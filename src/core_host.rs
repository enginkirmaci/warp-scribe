//! The narrow seam between the GPUI host and the headless core.
//!
//! The production controller/door/instance surface lives in
//! `warp-scribe-core` (T19) and is reached through one implementation of
//! [`CoreBackend`]; the headless host probes use a small fake snapshot behind
//! the same trait. The host never constructs or drives a session itself: it
//! only reads the cached snapshot, queues tray/window commands and drains
//! host-level requests relayed by the door.
//!
//! Everything on [`CoreBackend`] must be cheap and non-blocking except
//! [`CoreBackend::shutdown`], which is the explicit-quit path and is allowed
//! to wait for capture to stop, state to flush and the door/instance lock to
//! be released.

use std::time::Duration;

use warp_scribe_core::session::Phase;

/// The app-level view of the core state used by the tray, the overlay and the
/// placeholder main window. A snapshot is plain data and cheap to clone.
#[derive(Clone, Debug, PartialEq)]
pub struct CoreSnapshot {
    pub phase: Phase,
    pub elapsed: Duration,
    pub model: String,
    pub last_error: Option<String>,
    pub last_transcript: Option<String>,
    /// Uncommitted live text from the current take, when the core reports it.
    pub partial: Option<String>,
    /// Live voice-level bands for the overlay's display; empty when the core
    /// has not reported any (the T21 placeholder draws a static marker).
    pub level: Vec<f32>,
}

impl Default for CoreSnapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            elapsed: Duration::ZERO,
            model: "scribe_v3_live".into(),
            last_error: None,
            last_transcript: None,
            partial: None,
            level: Vec::new(),
        }
    }
}

impl CoreSnapshot {
    /// Whether the core is in an active take (preparing, recording or
    /// transcribing). The overlay is shown for exactly these phases in T21;
    /// T24 expands the state language.
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        )
    }

    /// The bounded plain-text detail for the tray tooltip and placeholder
    /// status: the last transcript, else the last error, else a quiet default.
    /// Never a window title or a key.
    pub fn detail(&self) -> &str {
        if let Some(text) = self
            .last_transcript
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            return text;
        }
        if let Some(error) = self.last_error.as_deref() {
            return error;
        }
        "No transcript yet"
    }

    /// Whether two snapshots differ in something the T21 surfaces show.
    /// Elapsed time advances on every read while a take is active and is
    /// deliberately ignored here so the pump does not repaint the tray every
    /// 40 ms for a clock the placeholder surfaces do not draw.
    pub fn visible_change(&self, next: &Self) -> bool {
        self.phase != next.phase
            || self.model != next.model
            || self.last_error != next.last_error
            || self.last_transcript != next.last_transcript
            || self.partial != next.partial
            || self.level != next.level
    }
}

/// A session command from the tray (or the host window) to the core. The
/// commands are non-blocking enqueues; the core serializes and applies them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreCommand {
    Start,
    Stop,
    Toggle,
}

/// A host-level request relayed by the core door: a second normal launch
/// forwards `open`, and `quit` asks the host to leave. The core owns the
/// door/instance lifecycle; the host owns the windows and GPUI exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRequest {
    Open,
    Quit,
}

/// A live update from the core between snapshots (partial text, level
/// bands). The production adapter may leave these empty when the core folds
/// the same values into its snapshot.
#[derive(Clone, Debug, PartialEq)]
pub enum CoreUpdate {
    Partial(Option<String>),
    Level(Vec<f32>),
}

/// The one interface the GPUI host has to the headless core.
pub trait CoreBackend: Send + Sync + 'static {
    /// Latest cached snapshot. Must not wait on the core thread or D-Bus.
    fn snapshot(&self) -> CoreSnapshot;

    /// Queue a session command. Must be non-blocking.
    fn command(&self, command: CoreCommand);

    /// Drain the host requests relayed by the door since the last poll.
    fn take_host_requests(&self) -> Vec<HostRequest>;

    /// Drain live updates (partial text, levels) since the last poll.
    fn take_updates(&self) -> Vec<CoreUpdate> {
        Vec::new()
    }

    /// Stop capture, flush state, unpublish the door endpoint and release the
    /// instance lock. Called once on the explicit-quit path; blocking until
    /// that cleanup completes is expected.
    fn shutdown(&self);
}
