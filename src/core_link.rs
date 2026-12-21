//! The production link between the T21 GPUI host and the headless core (T19),
//! plus the headless production wiring of the T17 session.
//!
//! The core owns the controller, the loopback door, the instance lock and the
//! `warp-scribe-core` runtime thread. This module only:
//!
//! - builds the production [`Session`] from the prepared settings/key/paths
//!   (PipeWire capture, Scribe realtime connector, the token-checked fcitx5
//!   router with the Wayland target probe, clipboard fallback, history
//!   effects);
//! - starts the controller with [`control::start_prepared`] and wraps its
//!   [`CoreHandle`] in the app's [`CoreBackend`] adapter.
//!
//! It adds no state machine, door, lock or session loop of its own.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::control::{
    self, ControlConfig, ControlError, CoreHandle, HostEvent as CoreHostEvent, LiveStatus,
    PreparedCore,
};
use warp_scribe_core::door::HostEvent as DoorHostEvent;
#[cfg(target_os = "linux")]
use warp_scribe_core::fcitx::{AddonClient, AddonError, AddonFuture, ZbusAddonClient};
use warp_scribe_core::history::{self, Entry, History};
#[cfg(target_os = "linux")]
use warp_scribe_core::inject::WaylandClipboard;
#[cfg(target_os = "linux")]
use warp_scribe_core::inject::{InjectError, Window, WindowProbe};
use warp_scribe_core::inject::{InjectSettings, Router};
use warp_scribe_core::key;
use warp_scribe_core::notify;
use warp_scribe_core::paths::{Env, Paths};
#[cfg(target_os = "linux")]
use warp_scribe_core::session::PwRecordFactory;
use warp_scribe_core::session::{RealtimeConnector, Session, SessionConfig, SessionEffects};
use warp_scribe_core::settings::{Settings, SettingsSnapshot, WindowBox};
#[cfg(windows)]
use warp_scribe_core::windows_input::{WindowsClipboard, WindowsInput};

use crate::core_host::{
    CoreBackend, CoreCommand, CoreSnapshot, CoreUpdate, FinishOutcome, HeldPlayer,
    HistoryPasteReply, HostRequest, InsertOutcome, LevelFrame, SettingsApplyResult,
};
use crate::hud::{self, LevelMeter};

/// The startup live-capability probe timeout. The per-take addon timeout is
/// `settings.commit_timeout_ms`, shared live with the session effects.
#[cfg(target_os = "linux")]
const LIVE_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

#[cfg(target_os = "linux")]
mod linux_input {
    use super::*;

    /// A lazily connected production fcitx5 addon client. The core session owns it
    /// on the core thread; it connects on the first take and reconnects after a
    /// lost fcitx5 service (the D-Bus connection is dropped on `fcitx_down`).
    #[derive(Clone)]
    pub(super) struct AppAddon {
        /// `settings.commit_timeout_ms`, shared with `AppEffects`: a live
        /// settings change on idle invalidates the cached D-Bus client on the
        /// next addon call so the new timeout takes effect without a restart.
        timeout_ms: Arc<AtomicU64>,
        client: Arc<tokio::sync::Mutex<Option<ZbusAddonClient>>>,
    }

    impl AppAddon {
        pub(super) fn new(timeout_ms: Arc<AtomicU64>) -> Self {
            Self {
                timeout_ms,
                client: Arc::new(tokio::sync::Mutex::new(None)),
            }
        }

        pub(super) fn timeout(&self) -> Duration {
            Duration::from_millis(self.timeout_ms.load(Ordering::SeqCst).max(1))
        }

        async fn client(&self) -> Result<ZbusAddonClient, AddonError> {
            let timeout = self.timeout();
            let mut guard = self.client.lock().await;
            if let Some(client) = guard.as_ref() {
                // `ZbusAddonClient` owns the timeout it was connected with; a
                // changed `commit_timeout_ms` reconnects on the next call.
                if client.timeout() == timeout {
                    return Ok(client.clone());
                }
                *guard = None;
            }
            let client = ZbusAddonClient::connect(timeout).await?;
            *guard = Some(client.clone());
            Ok(client)
        }

        async fn invalidate(&self) {
            *self.client.lock().await = None;
        }
    }

    impl AddonClient for AppAddon {
        fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
            Box::pin(async move {
                let client = self.client().await?;
                let result = client.focus_token().await;
                if matches!(result, Err(AddonError::FcitxDown(_))) {
                    self.invalidate().await;
                }
                result
            })
        }

        fn set_preedit_for<'a>(
            &'a self,
            token: &'a str,
            text: &'a str,
        ) -> AddonFuture<'a, Result<(), AddonError>> {
            Box::pin(async move {
                let client = self.client().await?;
                let result = client.set_preedit_for(token, text).await;
                if matches!(result, Err(AddonError::FcitxDown(_))) {
                    self.invalidate().await;
                }
                result
            })
        }

        fn commit_string_for<'a>(
            &'a self,
            token: &'a str,
            text: &'a str,
        ) -> AddonFuture<'a, Result<(), AddonError>> {
            Box::pin(async move {
                let client = self.client().await?;
                let result = client.commit_string_for(token, text).await;
                if matches!(result, Err(AddonError::FcitxDown(_))) {
                    self.invalidate().await;
                }
                result
            })
        }

        fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
            Box::pin(async move {
                let client = self.client().await?;
                let result = client.probe().await;
                if matches!(result, Err(AddonError::FcitxDown(_))) {
                    self.invalidate().await;
                }
                result
            })
        }
    }

    /// The production active-window probe for the input router. It reads the
    /// wlroots foreign-toplevel protocol through the T06 backend (never Hyprland
    /// IPC / hyprctl). If that protocol is unavailable on the compositor, it
    /// falls back to an addon-token-only guard: the fcitx5 focus token remains the
    /// primary safety check and no synthetic paste is ever sent (clipboard-only
    /// gate), so recording and token-checked insertion still work.
    pub(super) struct AppWindowProbe {
        pub(super) inner: Mutex<ProbeBackend>,
    }

    pub(super) enum ProbeBackend {
        #[cfg(target_os = "linux")]
        Wayland(Box<warp_scribe_core::paste_fallback::WaylandPaste>),
        Fallback,
    }

    impl AppWindowProbe {
        pub(super) fn connect() -> Self {
            #[cfg(target_os = "linux")]
            {
                match warp_scribe_core::paste_fallback::WaylandPaste::connect() {
                    Ok(paste) => Self {
                        inner: Mutex::new(ProbeBackend::Wayland(Box::new(paste))),
                    },
                    Err(error) => {
                        tracing::warn!(
                            "wayland target probe unavailable ({error}); using the addon-token-only guard"
                        );
                        Self {
                            inner: Mutex::new(ProbeBackend::Fallback),
                        }
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                Self {
                    inner: Mutex::new(ProbeBackend::Fallback),
                }
            }
        }
    }

    impl WindowProbe for AppWindowProbe {
        fn can_verify_target(&self) -> bool {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // The token-only fallback has no real window tracker: a history
            // re-paste must copy to the clipboard instead of trusting a focus
            // token alone. The Wayland foreign-toplevel probe can verify a real
            // external target.
            !matches!(&*guard, ProbeBackend::Fallback)
        }

        async fn active(&self) -> Result<Window, InjectError> {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &mut *guard {
                #[cfg(target_os = "linux")]
                ProbeBackend::Wayland(paste) => match paste.capture_target() {
                    Ok(target) => Ok(Window::new(target.handle.to_string(), target.app_id)),
                    // Report our own window as ours so the router refuses injection
                    // into Warp Scribe; `is_own_window` matches on the app id.
                    Err(warp_scribe_core::paste_fallback::PasteError::OwnWindowActive) => {
                        Ok(Window::new("warp-scribe-own", "warp-scribe"))
                    }
                    Err(warp_scribe_core::paste_fallback::PasteError::NoActiveTarget)
                    | Err(warp_scribe_core::paste_fallback::PasteError::AmbiguousActiveWindow) => {
                        Err(InjectError::NoWindow)
                    }
                    Err(error) => {
                        tracing::warn!("wayland target probe failed: {error}");
                        Err(InjectError::NoWindow)
                    }
                },
                ProbeBackend::Fallback => {
                    // No compositor probe: the addon token is the primary focus
                    // guard and the synthetic paste route is disabled. A stable
                    // external identity lets the router capture the token path.
                    Ok(Window::new("addon-token-only", "external"))
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
use linux_input::{AppAddon, AppWindowProbe, ProbeBackend};

/// Headless-probe seam: a production `AppWindowProbe` in its token-only
/// fallback state (no compositor tracker), so an integration probe can prove
/// the fallback history re-paste copies instead of committing.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn fallback_app_window_probe_for_probe() -> impl WindowProbe {
    AppWindowProbe {
        inner: Mutex::new(ProbeBackend::Fallback),
    }
}

/// Session effects owned by the app: history appends and the live partial /
/// level / finish updates for the overlay. Media, tones and failure
/// notifications are core-owned (the controller's production backends and
/// the session-owned cue player); the router's lost-live/copy notices go to
/// the generic desktop notification adapter below.
struct AppEffects {
    history: Arc<Mutex<History>>,
    /// Live updates to the host's 40 ms pump: partial text, 13-band levels,
    /// finish outcomes. The controller snapshot carries phase/status; these
    /// are the session-effect side channel T24 needs.
    updates: Arc<Mutex<Vec<CoreUpdate>>>,
    commit_timeout_ms: Arc<AtomicU64>,
    model: String,
    language: String,
    retention_days: u64,
    retention_entries: usize,
    meter: LevelMeter,
    last_partial: Option<std::time::Instant>,
    last_level: Option<std::time::Instant>,
}

impl AppEffects {
    fn emit(&self, update: CoreUpdate) {
        self.updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(update);
    }

    fn reset_signal(&mut self) {
        self.meter.reset();
        self.last_partial = None;
        self.last_level = None;
    }
}

impl SessionEffects for AppEffects {
    fn apply_settings(&mut self, settings: &Settings) {
        self.model = settings.display_model();
        self.language = settings.active_language().to_string();
        self.retention_days = settings.history_retention_days;
        self.retention_entries = settings.history_retention_entries;
        // Shared with the addon client inside the router: the next addon call
        // reconnects with this timeout when it changed.
        self.commit_timeout_ms
            .store(settings.commit_timeout_ms.max(1), Ordering::SeqCst);
    }

    async fn listening(&mut self) {
        self.reset_signal();
    }

    async fn partial(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        if !hud::partial_due(self.last_partial, now) {
            return;
        }
        self.last_partial = Some(now);
        // The old HUD showed the bounded tail of the live hypothesis, never
        // the committed transcript; throttled to four cards per second.
        self.emit(CoreUpdate::Partial(Some(hud::partial_tail(text))));
    }

    async fn transcribing(&mut self) {
        self.reset_signal();
        self.emit(CoreUpdate::Partial(None));
    }

    async fn done(&mut self) {
        self.reset_signal();
        self.emit(CoreUpdate::Outcome(FinishOutcome::Delivered));
    }

    async fn history(&mut self, text: &str, duration: Duration) {
        let now = history::now_ms();
        let entry = Entry::finished(
            self.model.clone(),
            self.language.clone(),
            text,
            duration,
            now,
        );
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Err(error) =
            history.append_with(entry, self.retention_days, self.retention_entries, now)
        {
            tracing::warn!("could not write history: {error}");
        }
    }

    async fn no_speech(&mut self) {
        self.reset_signal();
        self.emit(CoreUpdate::Outcome(FinishOutcome::NoSpeech));
    }

    async fn error(&mut self, message: &str) {
        self.reset_signal();
        self.emit(CoreUpdate::Outcome(FinishOutcome::Error {
            message: message.to_string(),
        }));
    }

    async fn heartbeat(&mut self) {
        self.emit(CoreUpdate::Heartbeat);
    }

    async fn level(&mut self, chunk: &[i16]) {
        let now = std::time::Instant::now();
        let level = self.meter.push(chunk, now);
        if self
            .last_level
            .is_some_and(|sent| now.saturating_duration_since(sent) < hud::LEVEL_INTERVAL)
        {
            return;
        }
        self.last_level = Some(now);
        self.emit(CoreUpdate::Level(LevelFrame {
            level,
            bands: self.meter.bands(),
        }));
    }
}

#[cfg(target_os = "linux")]
type ProductionSession = Session<
    PwRecordFactory,
    RealtimeConnector,
    Router<AppAddon, AppWindowProbe, WaylandClipboard, notify::InjectionNotifier>,
    AppEffects,
>;

#[cfg(windows)]
type ProductionRouter =
    Router<Arc<WindowsInput>, Arc<WindowsInput>, WindowsClipboard, notify::InjectionNotifier>;

#[cfg(windows)]
type ProductionSession = Session<
    warp_scribe_core::session::WasapiFactory,
    RealtimeConnector,
    ProductionRouter,
    AppEffects,
>;

/// Build the production T17 session from the prepared settings/key/paths. The
/// session is handed to the core thread; this never runs a take by itself.
fn build_session(
    settings: &Settings,
    paths: &Paths,
    env: &Env,
    history: Arc<Mutex<History>>,
    updates: Arc<Mutex<Vec<CoreUpdate>>>,
) -> ProductionSession {
    let inject_settings = InjectSettings::from(settings);
    let commit_timeout_ms = Arc::new(AtomicU64::new(settings.commit_timeout_ms.max(1)));
    #[cfg(target_os = "linux")]
    let addon = AppAddon::new(Arc::clone(&commit_timeout_ms));
    #[cfg(target_os = "linux")]
    let window = AppWindowProbe::connect();
    #[cfg(target_os = "linux")]
    let clipboard = WaylandClipboard::from_settings(&inject_settings);
    #[cfg(target_os = "linux")]
    let router = Router::new(
        addon,
        window,
        clipboard,
        notify::InjectionNotifier::system(),
        inject_settings,
    );
    #[cfg(windows)]
    let router = {
        let input = Arc::new(WindowsInput::system());
        let clipboard = WindowsClipboard::from_settings(&inject_settings);
        Router::new(
            Arc::clone(&input),
            Arc::clone(&input),
            clipboard,
            notify::InjectionNotifier::system(),
            inject_settings,
        )
    };

    let loaded_key = key::load(paths, env);
    for warning in &loaded_key.warnings {
        tracing::warn!("{warning}");
    }
    let connector = RealtimeConnector::for_engine(settings, paths, loaded_key.key);
    #[cfg(target_os = "linux")]
    let factory = PwRecordFactory::from_settings(settings);
    #[cfg(windows)]
    let factory = warp_scribe_core::session::WasapiFactory::from_settings(settings);
    let effects = AppEffects {
        history,
        updates,
        commit_timeout_ms,
        model: settings.display_model(),
        language: settings.active_language().to_string(),
        retention_days: settings.history_retention_days,
        retention_entries: settings.history_retention_entries,
        meter: LevelMeter::new(),
        last_partial: None,
        last_level: None,
    };
    let config = SessionConfig::from_settings(settings, paths);
    Session::new(factory, connector, router, effects, config)
}

/// One serialized settings worker: the loopback door validates and writes
/// through T10's `apply_changes` off the GPUI thread; writes drain in call
/// order and each result is picked up by the 40 ms host pump.
fn spawn_settings_worker(
    handle: Arc<CoreHandle>,
    updates: Arc<Mutex<Vec<CoreUpdate>>>,
    settings: Arc<Mutex<Option<SettingsSnapshot>>>,
) -> mpsc::Sender<BTreeMap<String, String>> {
    let (tx, rx) = mpsc::channel::<BTreeMap<String, String>>();
    let spawned = std::thread::Builder::new()
        .name("warp-scribe-settings-write".into())
        .spawn(move || {
            while let Ok(changes) = rx.recv() {
                let result = match handle.door_client() {
                    Ok(client) => match client.settings_set(changes) {
                        Ok(response) if response.ok => {
                            if let Some(snapshot) = response.settings.clone() {
                                *settings
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                    Some(snapshot.clone());
                                SettingsApplyResult {
                                    ok: true,
                                    error: None,
                                    note: response.note,
                                    snapshot: Some(snapshot),
                                }
                            } else {
                                SettingsApplyResult {
                                    ok: true,
                                    error: None,
                                    note: response.note,
                                    snapshot: None,
                                }
                            }
                        }
                        Ok(response) => SettingsApplyResult {
                            ok: false,
                            error: Some(
                                response
                                    .error
                                    .unwrap_or_else(|| "the core rejected the settings".into()),
                            ),
                            note: response.note,
                            snapshot: None,
                        },
                        Err(error) => SettingsApplyResult {
                            ok: false,
                            error: Some(error.to_string()),
                            note: None,
                            snapshot: None,
                        },
                    },
                    Err(error) => SettingsApplyResult {
                        ok: false,
                        error: Some(error.to_string()),
                        note: None,
                        snapshot: None,
                    },
                };
                updates
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(CoreUpdate::SettingsApplied(result));
            }
        });
    if let Err(error) = spawned {
        tracing::error!("could not start the settings worker: {error}");
    }
    tx
}

/// The app's production `CoreBackend` over a started T19 `CoreHandle`.
pub struct CoreLink {
    handle: Arc<CoreHandle>,
    updates: Arc<Mutex<Vec<CoreUpdate>>>,
    pending_requests: Arc<Mutex<Vec<HostRequest>>>,
    settings: Arc<Mutex<Option<SettingsSnapshot>>>,
    /// One settings worker per link: writes queue in call order and run off
    /// the foreground thread, so rapid toggles cannot overtake each other.
    settings_tx: Mutex<mpsc::Sender<BTreeMap<String, String>>>,
}

impl CoreLink {
    /// Build an adapter over a handle with empty live-update/settings state
    /// (used by probes that start a scripted session themselves).
    pub fn new(handle: Arc<CoreHandle>) -> Self {
        let updates = Arc::new(Mutex::new(Vec::new()));
        let settings = Arc::new(Mutex::new(None));
        let settings_tx = spawn_settings_worker(
            Arc::clone(&handle),
            Arc::clone(&updates),
            Arc::clone(&settings),
        );
        Self {
            handle,
            updates,
            pending_requests: Arc::new(Mutex::new(Vec::new())),
            settings,
            settings_tx: Mutex::new(settings_tx),
        }
    }

    fn with_state(
        handle: Arc<CoreHandle>,
        updates: Arc<Mutex<Vec<CoreUpdate>>>,
        settings: Arc<Mutex<Option<SettingsSnapshot>>>,
    ) -> Self {
        let settings_tx = spawn_settings_worker(
            Arc::clone(&handle),
            Arc::clone(&updates),
            Arc::clone(&settings),
        );
        Self {
            handle,
            updates,
            pending_requests: Arc::new(Mutex::new(Vec::new())),
            settings,
            settings_tx: Mutex::new(settings_tx),
        }
    }

    /// The underlying handle, for probes and shutdown assertions.
    pub fn handle(&self) -> &Arc<CoreHandle> {
        &self.handle
    }

    fn push_request(&self, request: HostRequest) {
        self.pending_requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request);
    }

    /// Drain the door's host-event queue: Open/Quit become pending host
    /// requests and a Settings event becomes a [`CoreUpdate::SettingsUpdated`]
    /// while refreshing the cached settings snapshot. Called from both
    /// `take_host_requests` and `take_updates`, so either order works.
    fn collect_door_events(&self) -> Vec<CoreUpdate> {
        let mut settings_updates = Vec::new();
        for event in self.handle.drain_host_events() {
            match event {
                DoorHostEvent::Open => {
                    self.push_request(HostRequest::Open);
                }
                DoorHostEvent::Quit => {
                    self.push_request(HostRequest::Quit);
                }
                DoorHostEvent::Settings(snapshot) => {
                    *self
                        .settings
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot.clone());
                    settings_updates.push(CoreUpdate::SettingsUpdated(snapshot));
                }
                DoorHostEvent::Status(_) => {
                    // Status is polled from the cached snapshot.
                }
            }
        }
        settings_updates
    }
}

impl CoreBackend for CoreLink {
    fn snapshot(&self) -> CoreSnapshot {
        let status = self.handle.snapshot();
        CoreSnapshot {
            phase: status.phase(),
            elapsed: status.elapsed(),
            model: status.model,
            last_error: status.last_error,
            last_transcript: status.last_transcript,
            // Partial text and the 13-band level arrive as AppEffects updates
            // through `take_updates`; the status cache has no such fields.
            partial: None,
            level: Vec::new(),
            last_outcome: status
                .last_outcome
                .as_deref()
                .and_then(InsertOutcome::from_wire),
            retry_available: status.retry_available,
            held_players: status
                .held_players
                .into_iter()
                .map(|player| HeldPlayer {
                    identity: player.identity,
                    mode: player.mode,
                })
                .collect(),
        }
    }

    fn command(&self, command: CoreCommand) {
        let delivered = match command {
            CoreCommand::Start => self.handle.start(),
            CoreCommand::Stop => self.handle.stop(),
            CoreCommand::Toggle => self.handle.toggle(),
            CoreCommand::RetryLast => self.handle.retry_last(),
            CoreCommand::MediaResume => self.handle.media_resume(),
            CoreCommand::CancelTranscription => self.handle.cancel_transcription(),
            CoreCommand::CancelDictation => self.handle.cancel_dictation(),
        };
        if !delivered {
            tracing::warn!("core command {command:?} was refused (queue full or shutting down)");
        }
    }

    fn take_host_requests(&self) -> Vec<HostRequest> {
        let settings_updates = self.collect_door_events();
        if !settings_updates.is_empty() {
            self.updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend(settings_updates);
        }
        std::mem::take(
            &mut *self
                .pending_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn take_updates(&self) -> Vec<CoreUpdate> {
        let door_updates = self.collect_door_events();
        let mut updates = std::mem::take(
            &mut *self
                .updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        updates.extend(door_updates);
        updates
    }

    fn shutdown(&self) {
        self.handle.shutdown();
    }

    fn settings_snapshot(&self) -> Option<SettingsSnapshot> {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_settings(&self, changes: BTreeMap<String, String>) {
        let sent = self
            .settings_tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .send(changes);
        if let Err(error) = sent {
            self.updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(CoreUpdate::SettingsApplied(SettingsApplyResult {
                    ok: false,
                    error: Some(format!("could not queue the settings change: {error}")),
                    note: None,
                    snapshot: None,
                }));
        }
    }

    fn set_window_box(&self, window_box: Option<WindowBox>) -> Result<SettingsSnapshot, String> {
        let response = self
            .handle
            .set_window_box(window_box)
            .map_err(|error| error.to_string())?;
        if !response.ok {
            return Err(response
                .error
                .unwrap_or_else(|| "the core rejected the window box".to_string()));
        }
        let snapshot = response.settings.ok_or_else(|| {
            "the core did not return the settings snapshot for the window box".to_string()
        })?;
        *self
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot.clone());
        Ok(snapshot)
    }

    fn history(&self) -> Option<Arc<Mutex<History>>> {
        Some(self.handle.history())
    }

    fn history_clear(&self, confirm: bool) -> Result<usize, String> {
        let before = self
            .handle
            .history()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        if !confirm {
            return Ok(before);
        }
        let response = self
            .handle
            .history_clear(true)
            .map_err(|error| error.to_string())?;
        if !response.ok {
            return Err(response
                .error
                .unwrap_or_else(|| "the core refused to clear history".into()));
        }
        Ok(before)
    }

    fn paste_last(&self, id: Option<&str>) -> Result<HistoryPasteReply, String> {
        let response = self
            .handle
            .paste_last(id)
            .map_err(|error| error.to_string())?;
        if !response.ok {
            return Err(response
                .error
                .unwrap_or_else(|| "the core refused to paste the history entry".into()));
        }
        Ok(HistoryPasteReply {
            outcome: response.paste_outcome.unwrap_or_else(|| "completed".into()),
            note: response.note,
        })
    }

    fn retry_last(&self) -> bool {
        self.handle.retry_last()
    }

    fn resume_media(&self) -> bool {
        self.handle.media_resume()
    }

    fn cancel_transcription(&self) -> bool {
        self.handle.cancel_transcription()
    }

    fn cancel_dictation(&self) -> bool {
        self.handle.cancel_dictation()
    }
}

/// Start the production core around the prepared settings/key/paths, acquiring
/// the instance lock and publishing the door on the core thread. Returns the
/// app's [`CoreBackend`] adapter.
pub fn start_prepared(
    prepared: PreparedCore,
    host_events: Option<std::sync::mpsc::Sender<CoreHostEvent>>,
    live: LiveStatus,
) -> Result<CoreLink, ControlError> {
    let settings = prepared.settings.clone();
    let paths = prepared.paths.clone();
    let env = prepared.env.clone();
    let history = prepared.history.clone();
    let key_present = key::load(&prepared.paths, &prepared.env).present();
    let initial_settings = SettingsSnapshot::new(&settings, &paths.settings_file, key_present);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let settings_cache = Arc::new(Mutex::new(Some(initial_settings)));
    let session = build_session(&settings, &paths, &env, history, Arc::clone(&updates));
    let mut config = ControlConfig::new(env.clone());
    config.host_events = host_events;
    config.live = live;
    // Production MPRIS pause/resume, cue tones and failure notifications are
    // opt-in in the controller; the standard backends are installed here and
    // stay backend-free for fake-only probes. The controller owns the
    // engage/release timing, cues, notifications and failure retry action;
    // AppEffects stays history/overlay/partial/level only.
    config = config.with_production_backends();
    let handle = control::start_prepared_with_config(session, prepared, config)?;
    let handle = Arc::new(handle);
    #[cfg(target_os = "linux")]
    spawn_live_probe(Arc::clone(&handle));
    #[cfg(windows)]
    handle.set_live(probe_live());
    Ok(CoreLink::with_state(handle, updates, settings_cache))
}

/// Probe the user's fcitx5 addon once in the background and publish the live
/// capability/fallback state on the core's status snapshot (the CLI's human
/// `status` and future doctor read it). This never logs a key or transcript;
/// a missing fcitx5/addon is a fallback reason, not a startup failure.
///
/// Limitation: this is a one-shot startup probe, so `status.live` does not
/// auto-refresh after an addon install/restart; `doctor` (or a later explicit
/// refresh) performs its own live check. The status cache also extrapolates
/// elapsed time only during Connecting/Recording/Finalising, so Error keeps
/// the elapsed values captured at failure.
#[cfg(target_os = "linux")]
fn spawn_live_probe(handle: Arc<CoreHandle>) {
    let _ = std::thread::Builder::new()
        .name("warp-scribe-live-probe".into())
        .spawn(move || {
            let live = probe_live();
            handle.set_live(live);
        });
}

#[cfg(target_os = "linux")]
fn probe_live() -> LiveStatus {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return LiveStatus {
                addon_loaded: false,
                probe_ok: false,
                fallback_reason: Some(format!("live probe could not start: {error}")),
            };
        }
    };
    runtime.block_on(async {
        match ZbusAddonClient::connect(LIVE_PROBE_TIMEOUT).await {
            Ok(client) => match client.probe().await {
                Ok(()) => LiveStatus {
                    addon_loaded: true,
                    probe_ok: true,
                    fallback_reason: None,
                },
                Err(error) => LiveStatus {
                    addon_loaded: false,
                    probe_ok: false,
                    fallback_reason: Some(error.to_string()),
                },
            },
            Err(error) => LiveStatus {
                addon_loaded: false,
                probe_ok: false,
                fallback_reason: Some(error.to_string()),
            },
        }
    })
}

/// The Windows input engine is compiled into the app, so live final-segment
/// insertion is a built-in capability rather than an installable addon. The
/// status wire fields keep their shared names (`addon_loaded`/`probe_ok`) for
/// CLI/JSON compatibility; no D-Bus probe is run on Windows. Whether a
/// particular foreground target is injectable is checked per take.
#[cfg(windows)]
fn probe_live() -> LiveStatus {
    LiveStatus {
        addon_loaded: true,
        probe_ok: true,
        fallback_reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn app_effects_apply_settings_updates_history_model_language_and_retention() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recordings/history.json");
        let (history, _) = History::open(&path);
        let history = Arc::new(Mutex::new(history));
        let updates = Arc::new(Mutex::new(Vec::new()));
        let commit_timeout_ms = Arc::new(AtomicU64::new(500));
        let mut effects = AppEffects {
            history: history.clone(),
            updates,
            commit_timeout_ms: Arc::clone(&commit_timeout_ms),
            model: "old-model".to_string(),
            language: "old-language".to_string(),
            retention_days: 30,
            retention_entries: 1000,
            meter: LevelMeter::new(),
            last_partial: None,
            last_level: None,
        };
        let settings = Settings {
            model: "scribe_v2_realtime".to_string(),
            language: "tr".to_string(),
            history_retention_days: 7,
            history_retention_entries: 1,
            ..Settings::default()
        };

        SessionEffects::apply_settings(&mut effects, &settings);
        assert_eq!(effects.model, "scribe_v2_realtime");
        assert_eq!(effects.language, "tr");
        assert_eq!(effects.retention_days, 7);
        assert_eq!(effects.retention_entries, 1);
        assert_eq!(
            commit_timeout_ms.load(Ordering::SeqCst),
            500,
            "the timeout stays at the loaded setting until apply_settings changes it"
        );

        // T19 live settings also updates the fcitx5 addon timeout shared with
        // the router's `AppAddon` (a changed value reconnects the cached
        // client on its next call).
        let faster = Settings {
            commit_timeout_ms: 1_200,
            ..settings.clone()
        };
        SessionEffects::apply_settings(&mut effects, &faster);
        assert_eq!(commit_timeout_ms.load(Ordering::SeqCst), 1_200);
        #[cfg(target_os = "linux")]
        {
            let addon = AppAddon::new(Arc::clone(&commit_timeout_ms));
            assert_eq!(addon.timeout(), Duration::from_millis(1_200));
            let faster_again = Settings {
                commit_timeout_ms: 250,
                ..settings.clone()
            };
            SessionEffects::apply_settings(&mut effects, &faster_again);
            assert_eq!(addon.timeout(), Duration::from_millis(250));
        }

        SessionEffects::history(&mut effects, "bir", Duration::from_secs(1)).await;
        tokio::time::sleep(Duration::from_millis(2)).await;
        SessionEffects::history(&mut effects, "iki", Duration::from_secs(1)).await;
        let entries = history.lock().unwrap().entries().to_vec();
        assert_eq!(
            entries.len(),
            1,
            "new retention_entries=1 trims the older entry"
        );
        assert_eq!(entries[0].text, "iki");
        assert_eq!(entries[0].model, "scribe_v2_realtime");
        assert_eq!(entries[0].language, "tr");
    }

    #[tokio::test]
    async fn app_effects_publish_partial_level_and_finish_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recordings/history.json");
        let (history, _) = History::open(&path);
        let updates = Arc::new(Mutex::new(Vec::new()));
        let mut effects = AppEffects {
            history: Arc::new(Mutex::new(history)),
            updates: Arc::clone(&updates),
            commit_timeout_ms: Arc::new(AtomicU64::new(500)),
            model: "scribe_v3_live".to_string(),
            language: "auto".to_string(),
            retention_days: 30,
            retention_entries: 1_000,
            meter: LevelMeter::new(),
            last_partial: None,
            last_level: None,
        };

        // Partial text is the old bounded, throttled tail: the first goes
        // through, an immediate second one is dropped.
        SessionEffects::partial(&mut effects, "merhaba dünya").await;
        SessionEffects::partial(&mut effects, "merhaba dünya iki").await;
        let first = updates.lock().unwrap().clone();
        assert_eq!(
            first,
            vec![CoreUpdate::Partial(Some("…merhaba dünya".into()))],
            "one throttled partial, bounded to the tail"
        );
        updates.lock().unwrap().clear();

        // A real chunk produces the 13-band frame; an immediate second chunk
        // is throttled to the old 80 ms level cadence.
        let tone: Vec<i16> = (0..1600)
            .map(|index| {
                let phase = std::f32::consts::TAU * 500.0 * index as f32 / 16_000.0;
                (0.5 * phase.sin() * 32767.0) as i16
            })
            .collect();
        SessionEffects::level(&mut effects, &tone).await;
        SessionEffects::level(&mut effects, &tone).await;
        let frames = updates.lock().unwrap().clone();
        assert_eq!(frames.len(), 1, "the 80 ms level cadence throttles");
        let CoreUpdate::Level(frame) = &frames[0] else {
            panic!("expected a level frame, got {:?}", frames[0]);
        };
        assert_eq!(frame.bands.len(), hud::BANDS);
        assert!(frame.level > 0.5, "the meter follows the real chunk");
        assert!(
            frame.bands.iter().any(|band| *band > 0.2),
            "the spectrum follows the 500 Hz tone: {:?}",
            frame.bands
        );
        updates.lock().unwrap().clear();

        // The quiet-session heartbeat is a liveness update the host's overlay
        // watchdog can see; it carries no text or level data.
        SessionEffects::heartbeat(&mut effects).await;
        assert_eq!(updates.lock().unwrap().clone(), vec![CoreUpdate::Heartbeat]);
        updates.lock().unwrap().clear();

        // Finish callbacks become the overlay's finish outcomes.
        SessionEffects::done(&mut effects).await;
        SessionEffects::no_speech(&mut effects).await;
        SessionEffects::error(&mut effects, "the microphone is unavailable").await;
        assert_eq!(
            updates.lock().unwrap().clone(),
            vec![
                CoreUpdate::Outcome(FinishOutcome::Delivered),
                CoreUpdate::Outcome(FinishOutcome::NoSpeech),
                CoreUpdate::Outcome(FinishOutcome::Error {
                    message: "the microphone is unavailable".into()
                }),
            ]
        );
        // Audio after listening has reset must not advance the meter again.
        SessionEffects::listening(&mut effects).await;
        updates.lock().unwrap().clear();
        SessionEffects::done(&mut effects).await;
        assert_eq!(
            updates.lock().unwrap().clone(),
            vec![CoreUpdate::Outcome(FinishOutcome::Delivered)]
        );
    }
}
