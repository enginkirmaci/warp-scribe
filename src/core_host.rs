//! The narrow seam between the GPUI host and the headless core.
//!
//! The production controller/door/instance surface lives in
//! `warp-scribe-core` (T19) and is reached through one implementation of
//! [`CoreBackend`]; the headless host probes use a small fake snapshot behind
//! the same trait. The host never constructs or drives a session itself: it
//! only reads the cached snapshot, queues commands and drains the updates the
//! core and the app's session effects publish.
//!
//! Everything on [`CoreBackend`] must be cheap and non-blocking except
//! [`CoreBackend::shutdown`], which is the explicit-quit path and is allowed
//! to wait for capture to stop, state to flush and the door/instance lock to
//! be released.
//!
//! ## API exposed for T25 and T30–T32
//!
//! - **Status / commands:** [`CoreSnapshot`] is the cached status the tray,
//!   overlay and window render; [`CoreCommand`] queues start/stop/toggle;
//!   [`CoreBackend::retry_last`] and [`CoreBackend::resume_media`] queue the
//!   T26 retry and T27 media-resume actions without blocking the UI.
//! - **Settings:** [`CoreBackend::settings_snapshot`] is the latest
//!   `SettingsSnapshot` (initial settings, then every door `Settings` update
//!   or UI `SettingsApplied` result). [`CoreBackend::set_settings`] validates
//!   and applies changes off the foreground thread; results arrive as
//!   [`CoreUpdate::SettingsApplied`] carrying the core's note/error and the
//!   refreshed snapshot. T30 writes settings through this pair.
//! - **History:** [`CoreBackend::history`] returns the shared history handle
//!   the controller and session effects write; T25 reads/deletes/clears
//!   through the core's `History` API under its lock.
//! - **Doctor:** read-only diagnostics stay headless in
//!   `warp_scribe_core::doctor` (T29). T30 must call it from a background task
//!   and never on the GPUI foreground thread; this seam does not run network
//!   or key verification itself.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::history::History;
use warp_scribe_core::session::Phase;
use warp_scribe_core::settings::{SettingsSnapshot, WindowBox};

use crate::hud::BANDS;

/// The result of the last take's insertion, as the core reports it when the
/// phase returns to idle. This is the `committed` / `copied` / `nothing`
/// contract; `None` means the take has not reported one yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    Committed,
    Copied,
    Nothing,
}

impl InsertOutcome {
    /// Parse the core's stable wire strings.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "committed" => Some(Self::Committed),
            "copied" => Some(Self::Copied),
            "nothing" => Some(Self::Nothing),
            _ => None,
        }
    }
}

/// A media player the core is currently holding (T27), as reported in the
/// status snapshot. Only identity and mode cross this seam; never a title or
/// device volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldPlayer {
    pub identity: String,
    pub mode: String,
}

impl HeldPlayer {
    pub fn is_held(&self) -> bool {
        !self.identity.trim().is_empty()
    }
}

/// The app-level view of the core state used by the tray, the overlay and the
/// main window. A snapshot is plain data and cheap to clone.
#[derive(Clone, Debug, PartialEq)]
pub struct CoreSnapshot {
    pub phase: Phase,
    pub elapsed: Duration,
    pub model: String,
    pub last_error: Option<String>,
    pub last_transcript: Option<String>,
    /// Uncommitted live text from the current take, when the host adapter has
    /// a live update for it (T24: carried through `CoreUpdate::Partial`).
    pub partial: Option<String>,
    /// Live 0..1 voice bands (T24: carried through `CoreUpdate::Level`).
    pub level: Vec<f32>,
    /// The last take's insertion result (`committed` / `copied` / `nothing`).
    pub last_outcome: Option<InsertOutcome>,
    /// Whether the core has a finalised failed take available for retry.
    pub retry_available: bool,
    /// Players currently held by the media pause ticket.
    pub held_players: Vec<HeldPlayer>,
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
            last_outcome: None,
            retry_available: false,
            held_players: Vec::new(),
        }
    }
}

impl CoreSnapshot {
    /// Whether the core is in an active take (preparing, recording or
    /// transcribing).
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        )
    }

    /// The bounded plain-text detail for the tray tooltip: the last
    /// transcript, else the last error, else a quiet default. Never a window
    /// title or a key.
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

    /// Whether two snapshots differ in something the app surfaces show.
    /// Elapsed time advances on every read while a take is active and is
    /// deliberately ignored here so the pump does not repaint the tray every
    /// 40 ms for a clock the surfaces do not draw.
    pub fn visible_change(&self, next: &Self) -> bool {
        self.phase != next.phase
            || self.model != next.model
            || self.last_error != next.last_error
            || self.last_transcript != next.last_transcript
            || self.partial != next.partial
            || self.level != next.level
            || self.last_outcome != next.last_outcome
            || self.retry_available != next.retry_available
            || self.held_players != next.held_players
    }
}

/// A session command from the tray (or the host window) to the core. The
/// commands are non-blocking enqueues; the core serializes and applies them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreCommand {
    Start,
    Stop,
    Toggle,
    /// T26: retry the newest failed take.
    RetryLast,
    /// T27: release the media players held by the take.
    MediaResume,
    /// Abort a local Whisper finalisation (the overlay's right-hand X). The
    /// controller accepts it only while `engine = whisper` and the phase is
    /// `Finalising`; other phases and engines ignore it.
    CancelTranscription,
    /// Cancel an overlay-mode take while it is still connecting or recording,
    /// without finalising/copying it (the dictation card's right-hand X).
    CancelDictation,
}

/// A host-level request relayed by the core door: a second normal launch
/// forwards `open`, and `quit` asks the host to leave. The core owns the
/// door/instance lifecycle; the host owns the windows and GPUI exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRequest {
    Open,
    Quit,
}

/// One 80 ms voice frame for the overlay's thirteen-band display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LevelFrame {
    pub level: f32,
    pub bands: [f32; BANDS],
}

impl Default for LevelFrame {
    fn default() -> Self {
        Self {
            level: 0.0,
            bands: [0.0; BANDS],
        }
    }
}

impl LevelFrame {
    pub fn is_silent(&self) -> bool {
        self.level <= f32::EPSILON && self.bands.iter().all(|band| *band <= f32::EPSILON)
    }
}

/// The session's finish callbacks as they reach the overlay. `Delivered`
/// means text was produced; the host decides between Done and Copied from the
/// snapshot's `last_outcome` when the phase returns to idle.
#[derive(Clone, Debug, PartialEq)]
pub enum FinishOutcome {
    Delivered,
    NoSpeech,
    Error { message: String },
}

/// The result of a UI settings write: the core's note/error plus the refreshed
/// settings snapshot when the change was accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsApplyResult {
    pub ok: bool,
    pub error: Option<String>,
    pub note: Option<String>,
    pub snapshot: Option<SettingsSnapshot>,
}

/// One history re-paste result from the core's target-verified helper.
/// `outcome` is the stable `committed` / `copied` wire word; `note` is the
/// core's safe human message (never the transcript or a key). A `copied`
/// result already means the core copied the entry to the clipboard instead of
/// inserting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPasteReply {
    pub outcome: String,
    pub note: Option<String>,
}

/// A live update from the core between snapshots: partial text, voice level,
/// finish outcomes, liveness heartbeats, and settings refreshes/results.
#[derive(Clone, Debug, PartialEq)]
pub enum CoreUpdate {
    Partial(Option<String>),
    Level(LevelFrame),
    Outcome(FinishOutcome),
    /// The running session is alive; carries no data. Emitted at the
    /// session's heartbeat cadence while recording so a quiet take is not
    /// mistaken for an overdue overlay.
    Heartbeat,
    /// Settings changed elsewhere (CLI/door `settings_set`): a fresh snapshot.
    SettingsUpdated(SettingsSnapshot),
    /// Result of [`CoreBackend::set_settings`].
    SettingsApplied(SettingsApplyResult),
}

/// The one interface the GPUI host has to the headless core.
pub trait CoreBackend: Send + Sync + 'static {
    /// Latest cached snapshot. Must not wait on the core thread or D-Bus.
    fn snapshot(&self) -> CoreSnapshot;

    /// Queue a session command. Must be non-blocking.
    fn command(&self, command: CoreCommand);

    /// Drain the host requests relayed by the door since the last poll.
    fn take_host_requests(&self) -> Vec<HostRequest>;

    /// Drain live updates (partial text, levels, outcomes, settings) since
    /// the last poll.
    fn take_updates(&self) -> Vec<CoreUpdate> {
        Vec::new()
    }

    /// Stop capture, flush state, unpublish the door endpoint and release the
    /// instance lock. Called once on the explicit-quit path; blocking until
    /// that cleanup completes is expected.
    fn shutdown(&self);

    /// Latest cached settings snapshot, if the backend has one. The production
    /// adapter seeds this from `PreparedCore` and refreshes it from door
    /// `Settings` events and accepted UI writes.
    fn settings_snapshot(&self) -> Option<SettingsSnapshot> {
        None
    }

    /// Queue a settings change off the foreground thread. The result arrives
    /// as [`CoreUpdate::SettingsApplied`]; rejected values leave the running
    /// settings and file untouched.
    fn set_settings(&self, _changes: BTreeMap<String, String>) {}

    /// Save or clear the main-window box through the running controller (the
    /// core preserves unknown keys and clamps/drops boxes by the suite rules).
    /// Returns the refreshed settings snapshot; the host applies that whole
    /// snapshot so the window-box write never overwrites a newer CLI settings
    /// change with a stale cache. Blocking; the host pump calls it only when
    /// the sampled window box changed.
    fn set_window_box(&self, _window_box: Option<WindowBox>) -> Result<SettingsSnapshot, String> {
        Err("window-box persistence is unavailable in this backend".to_string())
    }

    /// The shared history document the controller and session effects write,
    /// for the T25 History view. Reading or mutating it is the caller's lock.
    fn history(&self) -> Option<Arc<Mutex<History>>> {
        None
    }

    /// Count or clear the shared history document through the controller.
    /// Blocking; callers off the GPUI foreground thread. `confirm = false`
    /// returns the exact entry count without changing anything; `true` clears
    /// and returns the count that was removed (through the core's serialized
    /// history path). T30's History clear link uses this seam; T25 reuses it.
    fn history_clear(&self, _confirm: bool) -> Result<usize, String> {
        Err("history clearing is unavailable in this backend".to_string())
    }

    /// Re-paste the newest history entry, or `id`, through the core's
    /// target-verified paste helper. Blocking; T25 calls it off the foreground
    /// thread after hiding the window and letting the external target settle.
    /// The reply carries the safe outcome (`committed` / `copied`) and note;
    /// the transcript is never returned.
    fn paste_last(&self, _id: Option<&str>) -> Result<HistoryPasteReply, String> {
        Err("history paste is unavailable in this backend".to_string())
    }

    /// Queue the T26 retry-last action. Returns false when the backend could
    /// not accept the request (for example, a shutting-down core).
    fn retry_last(&self) -> bool {
        false
    }

    /// Queue the T27 media-resume action. Returns false when the backend could
    /// not accept the request.
    fn resume_media(&self) -> bool {
        false
    }

    /// Queue cancellation of an in-progress local Whisper transcription.
    /// Returns false when the backend cannot accept the request.
    fn cancel_transcription(&self) -> bool {
        false
    }

    /// Queue cancellation of a still-active dictation.
    fn cancel_dictation(&self) -> bool {
        false
    }
}
