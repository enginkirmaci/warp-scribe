//! Linux input router and injection modes (T16).
//!
//! The router sits on top of the fcitx5 focus-token client
//! ([`crate::fcitx::AddonClient`]) and the no-input-context focus guard:
//!
//! * `auto`/`live`/`deferred` behaviour follows the plan matrix. A live
//!   session uses the focal token captured at take start for every preedit
//!   and commit, so a focus move can never retarget a later commit.
//! * `deferred` (and `auto` with `hold_live = false` or no live context)
//!   records the whole text and inserts it once at stop through the same
//!   token. If the token is stale, the addon is gone, the target changed, or
//!   Warp Scribe's own window is active, the uncommitted remainder is copied
//!   to the clipboard once instead.
//! * The T06 gate was accepted **clipboard-only** on 2026-12-15 (owner
//!   sign-off, docs/adr/0004-paste-focus.md): no-input-context and focus-loss
//!   cases copy the transcript and never send a synthetic key chord. The
//!   [`PasteSink::paste`] port exists only so a future approved route can be
//!   plugged in; its default refuses and the router never calls it.
//! * Warp Scribe's own windows (app-id `warp-scribe*`, checked through the
//!   same [`crate::paste_fallback::is_own_app_id`] rule as the T06 guard) are
//!   never injected into. The router remembers the external target address
//!   at take start and refuses live/deferred insertion if the active target
//!   changed or became our own window.
//! * Clipboard text handling is text-only and best effort (`wl-copy` via
//!   stdin so leading dashes and long text are safe). `restore` reads the
//!   previous text with `wl-paste` and puts it back best effort after a
//!   paste; in clipboard-only mode the transcript is left on the clipboard.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::fcitx::{AddonClient, AddonError};
use crate::settings::{ClipboardMode, InjectMode};

/// The T06 gate was accepted as clipboard-only for v0.1 (owner sign-off
/// 2026-12-15). No synthetic key chord is attempted anywhere in this module.
pub const PASTE_FALLBACK_ENABLED: bool = false;

/// Stable machine names for the injection fallbacks (the same vocabulary as
/// the old app's IPC/doctor contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// fcitx5 is running but the Warp Scribe addon is not exported.
    AddonMissing,
    /// No usable fcitx5 D-Bus service (or no session bus).
    FcitxDown,
    /// No focused input context / the token went away before insertion.
    FocusLost,
    /// fcitx5 answered, but the call failed or timed out.
    CommitFailed,
    /// A guarded paste was requested but the approved route is disabled.
    PasteFailed,
    /// Writing the transcript to the clipboard failed.
    ClipboardFailed,
    /// `inject = live` was asked for a push-to-talk session.
    LiveDisabled,
}

impl Status {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AddonMissing => "addon_missing",
            Self::FcitxDown => "fcitx_down",
            Self::FocusLost => "focus_lost",
            Self::CommitFailed => "commit_failed",
            Self::PasteFailed => "paste_failed",
            Self::ClipboardFailed => "clipboard_failed",
            Self::LiveDisabled => "live_disabled",
        }
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum InjectError {
    #[error("no focused window")]
    NoWindow,
    #[error("fcitx5 addon is not loaded: {0}")]
    AddonMissing(String),
    #[error("fcitx5 is not running: {0}")]
    FcitxDown(String),
    #[error("no focused text input")]
    FocusLost,
    #[error("commit failed: {0}")]
    CommitFailed(String),
    #[error("paste failed: {0}")]
    Paste(String),
    #[error("clipboard failed: {0}")]
    Clipboard(String),
}

impl InjectError {
    pub fn status(&self) -> Status {
        match self {
            Self::NoWindow | Self::FocusLost => Status::FocusLost,
            Self::AddonMissing(_) => Status::AddonMissing,
            Self::FcitxDown(_) => Status::FcitxDown,
            Self::CommitFailed(_) => Status::CommitFailed,
            Self::Paste(_) => Status::PasteFailed,
            Self::Clipboard(_) => Status::ClipboardFailed,
        }
    }
}

impl From<AddonError> for InjectError {
    fn from(error: AddonError) -> Self {
        match error {
            AddonError::AddonMissing(detail) => Self::AddonMissing(detail),
            AddonError::FcitxDown(detail) => Self::FcitxDown(detail),
            AddonError::FocusLost => Self::FocusLost,
            error @ (AddonError::Timeout(_) | AddonError::Failed(_)) => {
                Self::CommitFailed(error.to_string())
            }
        }
    }
}

fn status_from_addon(error: &AddonError) -> Status {
    match error {
        AddonError::AddonMissing(_) => Status::AddonMissing,
        AddonError::FcitxDown(_) => Status::FcitxDown,
        AddonError::FocusLost => Status::FocusLost,
        AddonError::Timeout(_) | AddonError::Failed(_) => Status::CommitFailed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictationVerb {
    Toggle,
    Start,
    Stop,
}

/// The active external window identity reported by a [`WindowProbe`].
///
/// `address` is an opaque, stable identity for the focused external target
/// (for example a foreign-toplevel handle). `app_id` is the app-id used to
/// keep Warp Scribe's own windows out of injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub address: String,
    pub app_id: String,
}

impl Window {
    pub fn new(address: impl Into<String>, app_id: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            app_id: app_id.into(),
        }
    }

    pub fn is_own_window(&self) -> bool {
        crate::paste_fallback::is_own_app_id(&self.app_id)
    }
}

#[allow(async_fn_in_trait)]
pub trait WindowProbe {
    async fn active(&self) -> Result<Window, InjectError>;

    /// Whether [`WindowProbe::active`] can verify a real external target from
    /// a window tracker. The token-only fallback probe returns `false` so a
    /// history re-paste copies to the clipboard instead of trusting an
    /// unverifiable focus token; ordinary dictation keeps its existing
    /// addon-token fallback behaviour. Defaults to `true`.
    fn can_verify_target(&self) -> bool {
        true
    }
}

/// Clipboard/paste sink. The router only calls [`PasteSink::copy`]: the T06
/// gate is clipboard-only. The default `paste` refuses; no implementation in
/// this module sends synthetic keys.
#[allow(async_fn_in_trait)]
pub trait PasteSink {
    async fn copy(&self, text: &str) -> Result<(), InjectError>;

    async fn paste(&self, text: &str) -> Result<(), InjectError> {
        let _ = text;
        Err(InjectError::Paste(
            "guarded paste is disabled (T06 clipboard-only route)".to_string(),
        ))
    }
}

pub trait Notifier {
    fn notify(&self, message: &str);
}

#[allow(async_fn_in_trait)]
impl<T: WindowProbe + ?Sized> WindowProbe for Arc<T> {
    async fn active(&self) -> Result<Window, InjectError> {
        (**self).active().await
    }

    fn can_verify_target(&self) -> bool {
        (**self).can_verify_target()
    }
}

#[allow(async_fn_in_trait)]
impl<T: PasteSink + ?Sized> PasteSink for Arc<T> {
    async fn copy(&self, text: &str) -> Result<(), InjectError> {
        (**self).copy(text).await
    }

    async fn paste(&self, text: &str) -> Result<(), InjectError> {
        (**self).paste(text).await
    }
}

impl<T: Notifier + ?Sized> Notifier for Arc<T> {
    fn notify(&self, message: &str) {
        (**self).notify(message);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectSettings {
    pub mode: InjectMode,
    pub live_preedit: bool,
    pub hold_live: bool,
    pub clipboard: ClipboardMode,
    pub paste_settle_ms: u64,
}

impl Default for InjectSettings {
    fn default() -> Self {
        Self {
            mode: InjectMode::Auto,
            live_preedit: true,
            hold_live: true,
            clipboard: ClipboardMode::Keep,
            paste_settle_ms: 250,
        }
    }
}

impl From<&crate::settings::Settings> for InjectSettings {
    fn from(settings: &crate::settings::Settings) -> Self {
        // Batch dictation has no live transcript: it keeps the recorded text
        // and inserts it once at stop, so even a saved `inject = live` takes
        // the deferred end-of-take path while batch mode is selected.
        // Clipboard and overlay modes keep their no-typing behaviour in both
        // dictation modes.
        let mode = match settings.inject {
            InjectMode::Clipboard | InjectMode::Overlay => settings.inject,
            _ if settings.dictation_mode == crate::settings::DictationMode::Batch => {
                InjectMode::Deferred
            }
            other => other,
        };
        Self {
            mode,
            live_preedit: settings.live_preedit,
            hold_live: settings.hold_live,
            clipboard: settings.clipboard,
            paste_settle_ms: settings.paste_settle_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    Live,
    Deferred,
    LiveUnavailable { status: Status, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// The text went in through the token-checked addon path.
    Committed,
    /// The text is on the clipboard (clipboard-only fallback).
    Copied,
    /// Nothing had to be inserted or copied.
    Nothing,
}

impl StopOutcome {
    /// Stable status string (`committed`/`copied`/`nothing`) for the door.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::Copied => "copied",
            Self::Nothing => "nothing",
        }
    }
}

/// The result of a target-verified history re-paste. `Committed` means the
/// text was inserted exactly once through the fcitx focus-token path;
/// `Copied` means insertion was refused or could not be confirmed and the
/// text was copied to the clipboard instead (never both). Failures are
/// returned as [`InjectError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryPasteOutcome {
    /// Inserted through the focus-token addon once.
    Committed { chars: usize },
    /// Copied instead of inserted; the reason is a safe human sentence.
    Copied { reason: String },
}

impl HistoryPasteOutcome {
    /// Stable machine name: `committed` or `copied`.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Committed { .. } => "committed",
            Self::Copied { .. } => "copied",
        }
    }

    pub const fn is_committed(&self) -> bool {
        matches!(self, Self::Committed { .. })
    }
}

/// One history re-paste result: the typed outcome plus the safe message the
/// CLI/UI may show. The transcript itself is never part of `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteHistoryResult {
    pub outcome: HistoryPasteOutcome,
    pub message: String,
}

impl PasteHistoryResult {
    pub fn committed(chars: usize) -> Self {
        Self {
            outcome: HistoryPasteOutcome::Committed { chars },
            message: format!("Pasted {chars} characters."),
        }
    }

    pub fn copied(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            outcome: HistoryPasteOutcome::Copied {
                reason: reason.clone(),
            },
            message: format!("Copied to clipboard instead: {reason}."),
        }
    }

    pub fn is_committed(&self) -> bool {
        self.outcome.is_committed()
    }

    /// The safe one-line summary, never the transcript.
    pub fn line(&self) -> String {
        self.message.clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Live,
    Deferred,
    LiveUnavailable,
    Clipboard,
}

pub struct Router<A, W, P, N> {
    addon: A,
    window: W,
    paste: P,
    notifier: N,
    settings: InjectSettings,
    state: State,
    token: Option<String>,
    start_window: Option<String>,
    committed: String,
    pending: String,
    needs_space: bool,
    /// Byte length of `pending` last copied to the clipboard. `pending` only
    /// grows; if more text is appended after `live_lost` copied a remainder,
    /// stop/abort copy the full pending text again so no appended text is lost.
    copied_pending_len: usize,
    preedit_cleared: bool,
}

impl<A, W, P, N> Router<A, W, P, N>
where
    A: AddonClient,
    W: WindowProbe,
    P: PasteSink,
    N: Notifier,
{
    pub fn new(addon: A, window: W, paste: P, notifier: N, settings: InjectSettings) -> Self {
        Self {
            addon,
            window,
            paste,
            notifier,
            settings,
            state: State::Idle,
            token: None,
            start_window: None,
            committed: String::new(),
            pending: String::new(),
            needs_space: false,
            copied_pending_len: 0,
            preedit_cleared: false,
        }
    }

    pub fn committed(&self) -> &str {
        &self.committed
    }

    pub fn pending(&self) -> &str {
        &self.pending
    }

    pub fn settings(&self) -> &InjectSettings {
        &self.settings
    }

    /// Replace the settings used by the next take (T19 live settings apply).
    /// The router is only reconfigured while idle. The clipboard helper keeps
    /// its construction-time copy: under the accepted T06 clipboard-only
    /// route `restore` is inert (no paste/restore is ever attempted), so only
    /// the router's own `paste_settle_ms`/mode/preedit/hold switches matter.
    pub fn set_inject_settings(&mut self, settings: InjectSettings) {
        self.settings = settings;
    }

    pub async fn start(&mut self, verb: DictationVerb) -> Result<StartOutcome, InjectError> {
        self.reset();
        if self.settings.mode.is_copy_only() {
            // Clipboard-only and overlay modes never touch the addon, a focus
            // token or synthetic input. Even with no focused window or with
            // Warp Scribe itself focused, record normally and copy once at
            // stop.
            self.state = State::Clipboard;
            return Ok(StartOutcome::Deferred);
        }
        let window = self.window.active().await?;
        let external = !window.is_own_window();
        self.start_window = if external { Some(window.address) } else { None };

        if !external {
            // Record normally, but never inject into Warp Scribe's own window.
            return match self.settings.mode {
                InjectMode::Live => {
                    self.state = State::LiveUnavailable;
                    Ok(StartOutcome::LiveUnavailable {
                        status: Status::FocusLost,
                        detail: "Warp Scribe window is focused".to_string(),
                    })
                }
                InjectMode::Auto
                | InjectMode::Deferred
                | InjectMode::Clipboard
                | InjectMode::Overlay => {
                    self.state = State::Deferred;
                    Ok(StartOutcome::Deferred)
                }
            };
        }

        if self.settings.mode == InjectMode::Deferred {
            self.state = State::Deferred;
            self.token = self.optional_token().await;
            return Ok(StartOutcome::Deferred);
        }

        let eligible = verb == DictationVerb::Toggle || self.settings.hold_live;
        if !eligible {
            if self.settings.mode == InjectMode::Live {
                self.state = State::LiveUnavailable;
                return Ok(StartOutcome::LiveUnavailable {
                    status: Status::LiveDisabled,
                    detail: "live is disabled for push-to-talk".to_string(),
                });
            }
            // auto + hold_live=false: record and insert the whole text at stop.
            self.state = State::Deferred;
            self.token = self.optional_token().await;
            return Ok(StartOutcome::Deferred);
        }

        match self.addon.focus_token().await {
            Ok(token) if !token.is_empty() => {
                self.token = Some(token);
                self.state = State::Live;
                Ok(StartOutcome::Live)
            }
            Ok(_) => self.no_live_context(Status::FocusLost, "no focused text input".to_string()),
            Err(error) => {
                let status = status_from_addon(&error);
                let detail = error.to_string();
                self.no_live_context(status, detail)
            }
        }
    }

    fn no_live_context(
        &mut self,
        status: Status,
        detail: String,
    ) -> Result<StartOutcome, InjectError> {
        if self.settings.mode == InjectMode::Auto {
            self.state = State::Deferred;
            Ok(StartOutcome::Deferred)
        } else {
            self.state = State::LiveUnavailable;
            Ok(StartOutcome::LiveUnavailable { status, detail })
        }
    }

    async fn optional_token(&self) -> Option<String> {
        match self.addon.focus_token().await {
            Ok(token) if !token.is_empty() => Some(token),
            _ => None,
        }
    }

    pub async fn partial(&mut self, text: &str) -> Result<(), InjectError> {
        if self.state != State::Live || !self.settings.live_preedit {
            return Ok(());
        }
        if !self.same_external_target().await {
            self.live_lost(Status::FocusLost, "focus changed").await?;
            return Ok(());
        }
        let Some(token) = self.token.clone() else {
            self.live_lost(Status::FocusLost, "no focused text input")
                .await?;
            return Ok(());
        };
        match self.addon.set_preedit_for(&token, text).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let status = status_from_addon(&error);
                let detail = error.to_string();
                self.live_lost(status, &detail).await?;
                Ok(())
            }
        }
    }

    pub async fn commit(&mut self, text: &str) -> Result<(), InjectError> {
        if text.is_empty() {
            return Ok(());
        }
        let payload = self.payload(text);

        match self.state {
            State::Live => {
                if !self.same_external_target().await {
                    self.pending.push_str(&payload);
                    self.needs_space = true;
                    self.live_lost(Status::FocusLost, "focus changed").await?;
                    return Ok(());
                }
                let Some(token) = self.token.clone() else {
                    self.pending.push_str(&payload);
                    self.needs_space = true;
                    self.live_lost(Status::FocusLost, "no focused text input")
                        .await?;
                    return Ok(());
                };
                match self.addon.commit_string_for(&token, &payload).await {
                    Ok(()) => {
                        self.committed.push_str(&payload);
                        self.needs_space = true;
                    }
                    Err(error) => {
                        self.pending.push_str(&payload);
                        self.needs_space = true;
                        let status = status_from_addon(&error);
                        let detail = error.to_string();
                        self.live_lost(status, &detail).await?;
                    }
                }
                Ok(())
            }
            State::Deferred | State::LiveUnavailable | State::Clipboard => {
                self.pending.push_str(&payload);
                self.needs_space = true;
                Ok(())
            }
            State::Idle => Ok(()),
        }
    }

    /// Deliver recovered text at most once: try direct insertion (paste) once,
    /// then clipboard copy once. Used by retry-last; it never uses the addon
    /// token path because there is no live take or focus token to guard.
    pub async fn deliver_recovered(&mut self, text: &str) -> Result<StopOutcome, InjectError> {
        if text.trim().is_empty() {
            return Ok(StopOutcome::Nothing);
        }
        if self.settings.mode.is_copy_only() {
            copy_to_clipboard(&self.paste, text).await?;
            return Ok(StopOutcome::Copied);
        }
        match self.paste.paste(text).await {
            Ok(()) => Ok(StopOutcome::Committed),
            Err(paste_error) => match self.paste.copy(text).await {
                Ok(()) => Ok(StopOutcome::Copied),
                Err(copy_error) => Err(InjectError::Paste(format!(
                    "{paste_error}; clipboard fallback: {copy_error}"
                ))),
            },
        }
    }

    /// Re-paste one history entry at most once. This is the T25/T34 reusable
    /// history handoff:
    ///
    /// * The currently active window must be an external target (never a
    ///   Warp Scribe window). If the target is our own window, the window
    ///   tracker is unavailable, or no external window is focused, the text
    ///   is copied to the clipboard instead.
    /// * A fresh fcitx focus token is requested only after the external target
    ///   is captured. The active window is checked again to be the same
    ///   external target before the single token-checked commit.
    /// * The addon commit is attempted exactly once. Any refusal (stale
    ///   token, focus change, missing addon, timeout, failed call) falls back
    ///   to one clipboard copy; it never retries the commit and never sends a
    ///   synthetic key chord (T06 remains clipboard-only).
    ///
    /// Returns `Ok(PasteHistoryResult)` with `Committed { chars }` or
    /// `Copied { reason }`; both carry a safe message without the transcript.
    /// A failed clipboard fallback returns `Err(InjectError::Clipboard)`.
    /// Empty text is an error, and the router must be idle (a take in
    /// progress never shares its token/state with a history paste).
    pub async fn paste_history(&mut self, text: &str) -> Result<PasteHistoryResult, InjectError> {
        if text.trim().is_empty() {
            return Err(InjectError::Paste("there is no text to paste".to_string()));
        }
        if self.state != State::Idle {
            return Err(InjectError::Paste(
                "a dictation is in progress; stop it before pasting a history entry".to_string(),
            ));
        }
        if self.settings.mode.is_copy_only() {
            let reason = if self.settings.mode == InjectMode::Overlay {
                "the Overlay injection mode is selected"
            } else {
                "the Clipboard injection mode is selected"
            };
            return self.copy_history_fallback(text, reason).await;
        }
        if !self.window.can_verify_target() {
            return self
                .copy_history_fallback(text, "the window tracker is unavailable")
                .await;
        }

        let target = match self.window.active().await {
            Ok(window) if !window.is_own_window() => window,
            Ok(_) => {
                return self
                    .copy_history_fallback(text, "Warp Scribe is focused")
                    .await;
            }
            Err(_) => {
                return self
                    .copy_history_fallback(text, "no external target could be confirmed")
                    .await;
            }
        };

        let token = match self.addon.focus_token().await {
            Ok(token) if !token.is_empty() => token,
            Ok(_) => {
                return self
                    .copy_history_fallback(text, "no focused text input")
                    .await;
            }
            Err(error) => {
                let reason = format!("the focus token is unavailable ({})", error.status_name());
                return self.copy_history_fallback(text, reason).await;
            }
        };

        let same_target = match self.window.active().await {
            Ok(current) => current.address == target.address && !current.is_own_window(),
            Err(_) => false,
        };
        if !same_target {
            return self.copy_history_fallback(text, "focus changed").await;
        }

        match self.addon.commit_string_for(&token, text).await {
            Ok(()) => Ok(PasteHistoryResult::committed(text.chars().count())),
            Err(error) => {
                let reason = if error.is_focus_lost() {
                    "focus changed".to_string()
                } else {
                    format!("insertion failed ({})", error.status_name())
                };
                self.copy_history_fallback(text, reason).await
            }
        }
    }

    async fn copy_history_fallback(
        &self,
        text: &str,
        reason: impl Into<String>,
    ) -> Result<PasteHistoryResult, InjectError> {
        copy_to_clipboard(&self.paste, text).await?;
        Ok(PasteHistoryResult::copied(reason))
    }

    pub async fn stop(&mut self) -> Result<StopOutcome, InjectError> {
        let outcome = match self.state {
            State::Live => {
                self.clear_preedit().await;
                StopOutcome::Committed
            }
            State::Deferred => {
                if self.pending.is_empty() {
                    StopOutcome::Nothing
                } else if self.token.is_some()
                    && self.start_window.is_some()
                    && self.same_external_target().await
                {
                    let token = self.token.clone().unwrap_or_default();
                    match self.addon.commit_string_for(&token, &self.pending).await {
                        Ok(()) => StopOutcome::Committed,
                        Err(error) => {
                            let status = status_from_addon(&error);
                            let detail = error.to_string();
                            self.copy_remainder().await?;
                            self.notifier.notify(&format!(
                                "Insertion failed ({}): {detail}; transcript copied",
                                status.as_str()
                            ));
                            StopOutcome::Copied
                        }
                    }
                } else {
                    let had_token = self.token.is_some();
                    self.copy_remainder().await?;
                    if had_token {
                        self.notifier.notify(
                            "Focus changed (focus_lost); transcript copied instead of inserted",
                        );
                    }
                    StopOutcome::Copied
                }
            }
            State::LiveUnavailable => {
                if self.pending.is_empty() {
                    StopOutcome::Nothing
                } else {
                    // Re-copy if text was appended after the last copy made
                    // when live failed; copy_remainder is a no-op when the
                    // whole pending text is already on the clipboard.
                    self.copy_remainder().await?;
                    StopOutcome::Copied
                }
            }
            State::Clipboard => {
                if self.pending.is_empty() {
                    StopOutcome::Nothing
                } else {
                    self.copy_remainder().await?;
                    StopOutcome::Copied
                }
            }
            State::Idle => StopOutcome::Nothing,
        };
        self.reset();
        Ok(outcome)
    }

    pub async fn cancel(&mut self) {
        if self.state == State::Live {
            self.clear_preedit().await;
        }
        self.reset();
    }

    /// Stop after a hard failure: clear preedit and copy any uncommitted
    /// remainder once, without pasting or notifying.
    pub async fn abort(&mut self) -> Result<(), InjectError> {
        if self.state == State::Live {
            self.clear_preedit().await;
        }
        if !self.pending.is_empty() {
            self.copy_remainder().await?;
        }
        self.reset();
        Ok(())
    }

    async fn live_lost(&mut self, status: Status, detail: &str) -> Result<(), InjectError> {
        if self.state != State::Live {
            return Ok(());
        }
        self.clear_preedit().await;
        self.state = State::LiveUnavailable;
        if self.pending.is_empty() {
            self.notifier.notify(&format!(
                "Live typing stopped ({}): {detail}",
                status.as_str()
            ));
            return Ok(());
        }
        self.copy_remainder().await?;
        self.notifier.notify(&format!(
            "Live typing stopped ({}): {detail}; remaining text copied",
            status.as_str()
        ));
        Ok(())
    }

    async fn copy_remainder(&mut self) -> Result<(), InjectError> {
        if self.pending.is_empty() || self.copied_pending_len >= self.pending.len() {
            return Ok(());
        }
        let text = self.pending.clone();
        copy_to_clipboard(&self.paste, &text).await?;
        self.copied_pending_len = self.pending.len();
        Ok(())
    }

    async fn clear_preedit(&mut self) {
        if self.preedit_cleared {
            return;
        }
        if let Some(token) = self.token.clone() {
            // Best effort: the addon also clears its own preedit on focus-out.
            let _ = self.addon.set_preedit_for(&token, "").await;
        }
        self.preedit_cleared = true;
    }

    async fn same_external_target(&self) -> bool {
        let Some(start) = self.start_window.as_deref() else {
            return false;
        };
        match self.window.active().await {
            Ok(window) => window.address == start && !window.is_own_window(),
            Err(_) => false,
        }
    }

    fn payload(&mut self, text: &str) -> String {
        if self.needs_space {
            format!(" {text}")
        } else {
            text.to_string()
        }
    }

    fn reset(&mut self) {
        self.state = State::Idle;
        self.token = None;
        self.start_window = None;
        self.committed.clear();
        self.pending.clear();
        self.needs_space = false;
        self.copied_pending_len = 0;
        self.preedit_cleared = false;
    }
}

async fn copy_to_clipboard<S: PasteSink + ?Sized>(sink: &S, text: &str) -> Result<(), InjectError> {
    match sink.copy(text).await {
        Ok(()) => Ok(()),
        Err(InjectError::Clipboard(detail)) => Err(InjectError::Clipboard(detail)),
        Err(other) => Err(InjectError::Clipboard(other.to_string())),
    }
}

/// Text-only clipboard adapter using `wl-copy`/`wl-paste`.
///
/// `wl-copy` always receives the text on stdin (never as an argument), so
/// leading dashes and long text work. Restore only reads/writes text MIME
/// types; images and other clipboard types are never touched. In the
/// clipboard-only route the router only calls [`PasteSink::copy`] and leaves
/// the transcript on the clipboard; the paste/restore helper remains
/// available for a future approved route.
pub struct WaylandClipboard {
    mode: ClipboardMode,
    settle: Duration,
    bin_dir: Option<PathBuf>,
}

impl WaylandClipboard {
    pub fn new(mode: ClipboardMode, settle: Duration) -> Self {
        Self {
            mode,
            settle,
            bin_dir: None,
        }
    }

    pub fn from_settings(settings: &InjectSettings) -> Self {
        Self::new(
            settings.clipboard,
            Duration::from_millis(settings.paste_settle_ms),
        )
    }

    /// Put test doubles in front of lookup. When set, the directory is the
    /// whole world for these commands (a missing double fails instead of
    /// touching the real clipboard).
    pub fn with_bin_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.bin_dir = Some(dir.into());
        self
    }

    fn command(&self, program: &str) -> tokio::process::Command {
        match &self.bin_dir {
            Some(dir) => tokio::process::Command::new(dir.join(program)),
            None => tokio::process::Command::new(program),
        }
    }

    async fn run(&self, program: &str, args: &[&str], input: Option<&str>) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;

        let mut command = self.command(program);
        command.args(args);
        command.stdin(if input.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        });
        let mut child = command
            .spawn()
            .map_err(|error| format!("{program}: {error}"))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin
                .write_all(input.as_bytes())
                .await
                .map_err(|error| format!("{program}: {error}"))?;
        }
        let status = child
            .wait()
            .await
            .map_err(|error| format!("{program}: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{program} exited {status}"))
        }
    }

    /// Put `text` on the clipboard. Text goes through stdin only, so long
    /// text and values starting with `-` are safe.
    pub async fn copy_text(&self, text: &str) -> Result<(), InjectError> {
        self.run("wl-copy", &[], Some(text))
            .await
            .map_err(InjectError::Clipboard)?;
        if !self.settle.is_zero() {
            tokio::time::sleep(self.settle).await;
        }
        Ok(())
    }

    /// Read the previous text clipboard when the policy is `restore`.
    /// Non-text clipboard contents are left alone: only text MIME types are
    /// queried, and a failure or empty result is treated as "no text".
    pub async fn previous_text(&self) -> Option<String> {
        if self.mode != ClipboardMode::Restore {
            return None;
        }
        for mime in ["text/plain;charset=utf-8", "text/plain", "text"] {
            let output = self
                .command("wl-paste")
                .args(["--no-newline", "--type", mime])
                .stdin(std::process::Stdio::null())
                .output()
                .await;
            let Ok(output) = output else {
                continue;
            };
            if output.status.success() && !output.stdout.is_empty() {
                return Some(String::from_utf8_lossy(&output.stdout).into_owned());
            }
        }
        None
    }

    /// Best-effort restore of the previous text clipboard; errors are
    /// deliberately ignored so a vanished clipboard never fails a take.
    pub async fn restore_text(&self, previous: &str) {
        let _ = self.run("wl-copy", &[], Some(previous)).await;
    }

    /// The approved v0.1 route is clipboard-only; a direct paste attempt is
    /// refused and sends no keys. Kept as an explicit method so callers do
    /// not mistake the default trait error for a successful paste.
    pub async fn paste_disabled(&self, text: &str) -> Result<(), InjectError> {
        let _ = text;
        Err(InjectError::Paste(
            "guarded paste is disabled (T06 clipboard-only route)".to_string(),
        ))
    }
}

impl PasteSink for WaylandClipboard {
    async fn copy(&self, text: &str) -> Result<(), InjectError> {
        self.copy_text(text).await
    }
}

/// Test-only helper: a window probe driven by a fixed sequence of addresses
/// (the last address repeats), matching the old injection tests.
pub struct ScriptedWindow {
    addresses: std::sync::Mutex<std::collections::VecDeque<Window>>,
}

impl ScriptedWindow {
    pub fn new(windows: impl IntoIterator<Item = Window>) -> Self {
        Self {
            addresses: std::sync::Mutex::new(windows.into_iter().collect()),
        }
    }
}

impl WindowProbe for ScriptedWindow {
    async fn active(&self) -> Result<Window, InjectError> {
        let mut windows = self
            .addresses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let window = if windows.len() > 1 {
            windows.pop_front()
        } else {
            windows.front().cloned()
        };
        window.ok_or(InjectError::NoWindow)
    }
}
