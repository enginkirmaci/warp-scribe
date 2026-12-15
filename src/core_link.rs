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

use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::control::{
    self, ControlError, CoreHandle, HostEvent as CoreHostEvent, HostRequest as CoreHostRequest,
    LiveStatus, PreparedCore,
};
use warp_scribe_core::fcitx::{AddonClient, AddonError, AddonFuture, ZbusAddonClient};
use warp_scribe_core::history::{self, Entry, History};
use warp_scribe_core::inject::WaylandClipboard;
use warp_scribe_core::inject::{
    InjectError, InjectSettings, Notifier, Router, Window, WindowProbe,
};
use warp_scribe_core::key;
use warp_scribe_core::paths::{Env, Paths};
use warp_scribe_core::session::{
    PwRecordFactory, RealtimeConnector, Session, SessionConfig, SessionEffects,
};
use warp_scribe_core::settings::Settings;

use crate::core_host::{CoreBackend, CoreCommand, CoreSnapshot, HostRequest};

/// The addon call timeout when dialing fcitx5. A missing fcitx5/daemon should
/// fail fast rather than stall a key release.
const ADDON_TIMEOUT: Duration = Duration::from_millis(500);

/// A lazily connected production fcitx5 addon client. The core session owns it
/// on the core thread; it connects on the first take and reconnects after a
/// lost fcitx5 service (the D-Bus connection is dropped on `fcitx_down`).
#[derive(Clone)]
struct AppAddon {
    timeout: Duration,
    client: Arc<tokio::sync::Mutex<Option<ZbusAddonClient>>>,
}

impl AppAddon {
    fn new() -> Self {
        Self {
            timeout: ADDON_TIMEOUT,
            client: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    async fn client(&self) -> Result<ZbusAddonClient, AddonError> {
        let mut guard = self.client.lock().await;
        if let Some(client) = guard.as_ref() {
            return Ok(client.clone());
        }
        let client = ZbusAddonClient::connect(self.timeout).await?;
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
struct AppWindowProbe {
    inner: Mutex<ProbeBackend>,
}

enum ProbeBackend {
    #[cfg(target_os = "linux")]
    Wayland(Box<warp_scribe_core::paste_fallback::WaylandPaste>),
    Fallback,
}

impl AppWindowProbe {
    fn connect() -> Self {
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

/// Router notifications (focus lost, copied remainder, insertion failed) go
/// to the rolling log as plain status sentences, never the transcript.
struct LogNotifier;

impl Notifier for LogNotifier {
    fn notify(&self, message: &str) {
        tracing::info!("{message}");
    }
}

/// Session effects for the T21 vertical slice: finished takes with text are
/// appended to the shared history document with the loaded retention policy.
/// Media pause, tones, overlays and notifications are T24/T27/T28.
struct AppEffects {
    history: Arc<Mutex<History>>,
    model: String,
    language: String,
    retention_days: u64,
    retention_entries: usize,
}

impl SessionEffects for AppEffects {
    fn apply_settings(&mut self, settings: &Settings) {
        self.model = settings.model.clone();
        self.language = settings.language.clone();
        self.retention_days = settings.history_retention_days;
        self.retention_entries = settings.history_retention_entries;
    }

    async fn listening(&mut self) {}

    async fn partial(&mut self, _text: &str) {}

    async fn transcribing(&mut self) {}

    async fn done(&mut self) {}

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

    async fn no_speech(&mut self) {}

    async fn error(&mut self, _message: &str) {}

    async fn heartbeat(&mut self) {}
}

type ProductionSession = Session<
    PwRecordFactory,
    RealtimeConnector,
    Router<AppAddon, AppWindowProbe, WaylandClipboard, LogNotifier>,
    AppEffects,
>;

/// Build the production T17 session from the prepared settings/key/paths. The
/// session is handed to the core thread; this never runs a take by itself.
fn build_session(
    settings: &Settings,
    paths: &Paths,
    env: &Env,
    history: Arc<Mutex<History>>,
) -> ProductionSession {
    let inject_settings = InjectSettings::from(settings);
    let addon = AppAddon::new();
    let window = AppWindowProbe::connect();
    let clipboard = WaylandClipboard::from_settings(&inject_settings);
    let router = Router::new(addon, window, clipboard, LogNotifier, inject_settings);

    let loaded_key = key::load(paths, env);
    for warning in &loaded_key.warnings {
        tracing::warn!("{warning}");
    }
    let connector = RealtimeConnector::scribe(settings, loaded_key.key);
    let factory = PwRecordFactory::from_settings(settings);
    let effects = AppEffects {
        history,
        model: settings.model.clone(),
        language: settings.language.clone(),
        retention_days: settings.history_retention_days,
        retention_entries: settings.history_retention_entries,
    };
    let config = SessionConfig::from_settings(settings, paths);
    Session::new(factory, connector, router, effects, config)
}

/// The app's production `CoreBackend` over a started T19 `CoreHandle`.
pub struct CoreLink {
    handle: Arc<CoreHandle>,
}

impl CoreLink {
    pub fn new(handle: Arc<CoreHandle>) -> Self {
        Self { handle }
    }

    /// The underlying handle, for probes and shutdown assertions.
    pub fn handle(&self) -> &Arc<CoreHandle> {
        &self.handle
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
            // T19's status contract has no partial/level fields yet; the host
            // adapter leaves them empty (T24/overlay states can extend this).
            partial: None,
            level: Vec::new(),
        }
    }

    fn command(&self, command: CoreCommand) {
        let delivered = match command {
            CoreCommand::Start => self.handle.start(),
            CoreCommand::Stop => self.handle.stop(),
            CoreCommand::Toggle => self.handle.toggle(),
        };
        if !delivered {
            tracing::warn!("core command {command:?} was refused (queue full or shutting down)");
        }
    }

    fn take_host_requests(&self) -> Vec<HostRequest> {
        self.handle
            .take_host_requests()
            .into_iter()
            .map(|request| match request {
                CoreHostRequest::Open => HostRequest::Open,
                CoreHostRequest::Quit => HostRequest::Quit,
            })
            .collect()
    }

    fn shutdown(&self) {
        self.handle.shutdown();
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
    let session = build_session(&settings, &paths, &env, history);
    let handle = control::start_prepared(session, prepared, host_events, live)?;
    let handle = Arc::new(handle);
    spawn_live_probe(Arc::clone(&handle));
    Ok(CoreLink::new(handle))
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
fn spawn_live_probe(handle: Arc<CoreHandle>) {
    let _ = std::thread::Builder::new()
        .name("warp-scribe-live-probe".into())
        .spawn(move || {
            let live = probe_live();
            handle.set_live(live);
        });
}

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
        match ZbusAddonClient::connect(ADDON_TIMEOUT).await {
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
        let mut effects = AppEffects {
            history: history.clone(),
            model: "old-model".to_string(),
            language: "old-language".to_string(),
            retention_days: 30,
            retention_entries: 1000,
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
}
