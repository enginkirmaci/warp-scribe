//! The headless Warp Scribe core controller and its lifecycle.
//!
//! One controller owns the loaded settings, the history document, the
//! dictation session and the loopback door, and drives the session pump on its
//! own thread with a private current-thread tokio runtime. The GPUI host never
//! constructs or drives a session: it starts a [`CoreHandle`], reads the
//! thread-safe [`door::StatusSnapshot`] on its 40 ms pump, enqueues session
//! commands, drains host events, and calls [`CoreHandle::shutdown`] on the
//! explicit quit path.
//!
//! Startup order is deliberate:
//!
//! 1. resolve the app paths and take the single-instance lock (a second core
//!    fails with [`ControlError::AlreadyRunning`] without touching the live
//!    endpoint or settings);
//! 2. load settings (clamping/defaulting, never crashing on a broken file) and
//!    history (corrupt files are backed up by the history module);
//! 3. bind the loopback door inside the core thread and publish `ipc.token`
//!    first and `ipc.port` last;
//! 4. serve commands serialized in the run loop, with the shared status cache
//!    answering `ping`/`status` directly from connection tasks.
//!
//! `settings_set` validates and writes through T10's `apply_changes`; while a
//! take is active only `keyterms` is accepted, and it is forwarded live to the
//! session. `quit` stops capture, unpublishes the endpoint, releases the
//! instance lock and signals the host through [`HostEvent::Quit`].

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::{mpsc, watch};

use crate::door::{self, Command, DoorClient, DoorCommand, DoorError, DoorState, HostEventQueue};
use crate::history::History;
use crate::inject::DictationVerb;
use crate::instance::InstanceLock;
use crate::media::{self, Media};
use crate::notify;
use crate::paths::{Env, Paths};
use crate::recovery::{self, RetryAction, RetryResult};
use crate::session::{Phase, Pump, SessionControl, SessionError, Snapshot as SessionSnapshot};
use crate::settings::{self, Settings, SettingsSnapshot, WindowBox};
use crate::tones::{self, TonePlayer};

pub use crate::door::{
    Endpoint, HostEvent, HostRequest, LiveStatus, StatusSnapshot, endpoint, endpoint_in,
};

#[derive(Clone)]
pub struct ControlConfig {
    /// The process environment snapshot (HOME/XDG/key env); tests pass a
    /// scratch one and never touch the real user tree.
    pub env: Env,
    /// Optional external host-event sink. The handle always keeps its own
    /// bounded queue as well, so an adapter may drain either one.
    pub host_events: Option<Sender<HostEvent>>,
    /// The injected live addon capability/fallback state for status snapshots.
    pub live: LiveStatus,
    /// Optional MPRIS player backend. `None` disables the media driver (safe
    /// for fake-only tests/probes); production injects [`media::Mpris`].
    pub media: Option<Arc<dyn media::Backend>>,
    /// Verification delay after `Pause`; `None` uses [`media::PAUSE_VERIFY`].
    pub media_verify: Option<Duration>,
    /// Delay before a finished take gives paused media back; defaults to
    /// [`media::MEDIA_RESUME_DELAY`] (2 s).
    pub media_resume_delay: Duration,
    /// Optional cue playback backend; `None` disables tones in the controller.
    pub tones: Option<Arc<dyn tones::Playback>>,
    /// Optional generic desktop notification backend; `None` disables the
    /// controller's failure notification.
    pub notifications: Option<Arc<dyn notify::Backend>>,
}

impl ControlConfig {
    pub fn new(env: Env) -> Self {
        Self {
            env,
            host_events: None,
            live: LiveStatus::default(),
            media: None,
            media_verify: None,
            media_resume_delay: media::MEDIA_RESUME_DELAY,
            tones: None,
            notifications: None,
        }
    }

    pub fn from_process() -> Self {
        Self::new(Env::from_process())
    }

    pub fn with_host_events(mut self, sender: Sender<HostEvent>) -> Self {
        self.host_events = Some(sender);
        self
    }

    pub fn with_live(mut self, live: LiveStatus) -> Self {
        self.live = live;
        self
    }

    /// Inject the MPRIS backend used by the controller's media driver.
    pub fn with_media(mut self, backend: Arc<dyn media::Backend>) -> Self {
        self.media = Some(backend);
        self
    }

    /// Override the pause verification delay (tests use zero).
    pub fn with_media_verify(mut self, delay: Duration) -> Self {
        self.media_verify = Some(delay);
        self
    }

    /// Override the media release delay (production is 2 s; tests use zero or
    /// a short window).
    pub fn with_media_resume_delay(mut self, delay: Duration) -> Self {
        self.media_resume_delay = delay;
        self
    }

    /// Inject the cue playback backend used by the controller.
    pub fn with_tones(mut self, playback: Arc<dyn tones::Playback>) -> Self {
        self.tones = Some(playback);
        self
    }

    /// Inject the failure-notification backend.
    pub fn with_notifications(mut self, backend: Arc<dyn notify::Backend>) -> Self {
        self.notifications = Some(backend);
        self
    }

    /// Enable the three production feedback backends at once: generic MPRIS
    /// media control, `pw-play` cue playback and `notify-send` failure
    /// notifications. This is the one-line helper an app's production wiring
    /// uses; the constructor defaults stay backend-free so fake-only tests and
    /// probes never touch a live session bus, audio server or notification
    /// daemon.
    pub fn with_production_backends(mut self) -> Self {
        self.media = Some(Arc::new(media::Mpris::new()));
        self.tones = Some(Arc::new(tones::SystemPlayback));
        self.notifications = Some(Arc::new(notify::SystemNotifier::new()));
        self
    }

    /// Process environment plus the production feedback backends.
    pub fn production_from_process() -> Self {
        Self::from_process().with_production_backends()
    }
}

/// The production media, tone and notification backends collected from a
/// [`ControlConfig`]. Keeping them in one in-crate value makes the app wiring
/// minimal: `core_link` only passes the three standard backends, and the
/// controller owns engage/release, cues and failure notifications.
#[derive(Clone)]
struct RuntimeBackends {
    media: Option<Arc<dyn media::Backend>>,
    media_verify: Duration,
    media_resume_delay: Duration,
    tones: Option<Arc<dyn tones::Playback>>,
    notifications: Option<Arc<dyn notify::Backend>>,
}

impl RuntimeBackends {
    fn from_config(config: &ControlConfig) -> Self {
        Self {
            media: config.media.clone(),
            media_verify: config.media_verify.unwrap_or(media::PAUSE_VERIFY),
            media_resume_delay: config.media_resume_delay,
            tones: config.tones.clone(),
            notifications: config.notifications.clone(),
        }
    }
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self::from_process()
    }
}

/// The prepared state after the settings/history load. `prepare` takes the
/// instance lock first, loads settings/history, and lets a host build its
/// session from the loaded settings (with async work if it needs it) before
/// handing the same state to [`start_prepared`]. The carried lock is held for
/// this whole window and passed to the core thread at [`start_prepared`], so a
/// racing second launch fails with [`ControlError::AlreadyRunning`] before it
/// can write settings or a history backup.
#[derive(Debug)]
pub struct PreparedCore {
    pub env: Env,
    pub paths: Paths,
    pub settings: Settings,
    pub warnings: Vec<String>,
    /// Shared with the controller: session effects may clone this handle to
    /// append finished takes while the controller owns the document.
    pub history: Arc<Mutex<History>>,
    /// Taken by `prepare`; moved into the core thread by `start_prepared`.
    lock: Option<InstanceLock>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ControlError {
    #[error("Warp Scribe is already running")]
    AlreadyRunning,
    #[error("cannot resolve the Warp Scribe paths: {0}")]
    Paths(String),
    #[error("cannot take the Warp Scribe instance lock: {0}")]
    Instance(String),
    #[error("cannot start the Warp Scribe core: {0}")]
    Startup(String),
    #[error("cannot bind the loopback door: {0}")]
    Door(String),
    #[error("cannot publish the loopback door endpoint: {0}")]
    Publish(String),
}

fn build_prepared(env: &Env, paths: &Paths) -> PreparedCore {
    let (settings, mut warnings, settings_error) = Settings::load_or_default(&paths.settings_file);
    if let Some(error) = settings_error {
        warnings.push(error);
    }
    let (mut history, history_warnings) = History::open(&paths.history_file);
    warnings.extend(history_warnings);
    history.set_writes_enabled(settings.history);
    PreparedCore {
        env: env.clone(),
        paths: paths.clone(),
        settings,
        warnings,
        history: Arc::new(Mutex::new(history)),
        lock: None,
    }
}

/// Lock-first preparation: take the single-instance lock, then load
/// settings/history. A second launch fails with
/// [`ControlError::AlreadyRunning`] here, before the settings or history loader
/// can touch any file. A host that needs async setup before creating its
/// session can call this, build the session, then call [`start_prepared`]
/// (which reuses the carried lock).
pub fn prepare(env: &Env) -> Result<PreparedCore, ControlError> {
    let paths = Paths::discover(env).map_err(|error| ControlError::Paths(error.to_string()))?;
    let lock = InstanceLock::acquire(&paths.instance_lock_file)
        .map_err(|error| ControlError::Instance(error.to_string()))?;
    let Some(lock) = lock else {
        return Err(ControlError::AlreadyRunning);
    };
    let mut prepared = build_prepared(env, &paths);
    prepared.lock = Some(lock);
    Ok(prepared)
}

/// Start a core around an already-built session.
pub fn start<S>(session: S, config: ControlConfig) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    start_with(config, |_, _, _| session)
}

/// Like [`start`], but builds the session from the loaded settings, paths and
/// environment after the instance lock was taken.
pub fn start_with<S, F>(config: ControlConfig, build: F) -> Result<CoreHandle, ControlError>
where
    F: FnOnce(&Settings, &Paths, &Env) -> S,
    S: SessionControl + Send + 'static,
{
    let paths =
        Paths::discover(&config.env).map_err(|error| ControlError::Paths(error.to_string()))?;
    let lock = InstanceLock::acquire(&paths.instance_lock_file)
        .map_err(|error| ControlError::Instance(error.to_string()))?;
    let Some(lock) = lock else {
        return Err(ControlError::AlreadyRunning);
    };
    let prepared = build_prepared(&config.env, &paths);
    let session = build(&prepared.settings, &prepared.paths, &prepared.env);
    start_prepared_inner(session, prepared, config, lock)
}

/// Start a core from a lock-first [`PreparedCore`]: takes over the instance
/// lock that `prepare` acquired and carried (a second core was already refused
/// there), binds and publishes the door and serves on a dedicated thread.
pub fn start_prepared<S>(
    session: S,
    prepared: PreparedCore,
    host_events: Option<Sender<HostEvent>>,
    live: LiveStatus,
) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    let mut config = ControlConfig::new(prepared.env.clone());
    config.host_events = host_events;
    config.live = live;
    start_prepared_with_config(session, prepared, config)
}

/// Like [`start_prepared`], with a full [`ControlConfig`] so a production
/// host can inject the MPRIS, tone and notification backends. The prepared
/// core's carried instance lock is reused; the config's path/env fields are
/// ignored because the prepared core already resolved them.
pub fn start_prepared_with_config<S>(
    session: S,
    mut prepared: PreparedCore,
    config: ControlConfig,
) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    let lock = prepared.lock.take().ok_or_else(|| {
        ControlError::Startup(
            "the prepared core does not hold the instance lock; call prepare() first".to_string(),
        )
    })?;
    start_prepared_inner(session, prepared, config, lock)
}

fn start_prepared_inner<S>(
    session: S,
    prepared: PreparedCore,
    config: ControlConfig,
    lock: InstanceLock,
) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    let PreparedCore {
        env,
        paths,
        settings,
        warnings,
        history,
        lock: _,
    } = prepared;

    let runtime_backends = RuntimeBackends::from_config(&config);
    let host_events = config.host_events;
    let live = config.live;
    let initial = session.status();
    let cache = Arc::new(door::StatusCache::new(live, &initial));
    let host_queue = Arc::new(HostEventQueue::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (command_tx, command_rx) = mpsc::channel::<DoorCommand>(64);
    let thread_commands = command_tx.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u16, ControlError>>();

    let thread_cache = cache.clone();
    let thread_queue = host_queue.clone();
    let thread_history = history.clone();
    let config_dir = paths.config_dir.clone();
    let handle_history = history.clone();
    let handle_warnings = warnings;

    let join = thread::Builder::new()
        .name("warp-scribe-core".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready_tx.send(Err(ControlError::Startup(error.to_string())));
                    return;
                }
            };
            runtime.block_on(core_thread_main(
                session,
                env,
                paths,
                settings,
                thread_history,
                host_events,
                thread_cache,
                thread_queue,
                thread_commands,
                command_rx,
                shutdown_rx,
                lock,
                ready_tx,
                runtime_backends,
            ));
        })
        .map_err(|error| ControlError::Startup(error.to_string()))?;

    let port = match ready_rx.recv() {
        Ok(Ok(port)) => port,
        Ok(Err(error)) => {
            let _ = join.join();
            return Err(error);
        }
        Err(_) => {
            let _ = join.join();
            return Err(ControlError::Startup(
                "the core thread ended before publishing its endpoint".to_string(),
            ));
        }
    };

    Ok(CoreHandle {
        port,
        join: Mutex::new(Some(join)),
        shutdown: shutdown_tx,
        cache,
        commands: command_tx,
        host_queue,
        config_dir,
        warnings: handle_warnings,
        history: handle_history,
    })
}

/// The thread-safe handle to a running headless core.
///
/// Every method is cheap and non-blocking except [`CoreHandle::shutdown`]
/// (and its drop), which stops capture, unpublishes the door, releases the
/// instance lock and joins the core thread.
pub struct CoreHandle {
    port: u16,
    join: Mutex<Option<JoinHandle<()>>>,
    shutdown: watch::Sender<bool>,
    cache: Arc<door::StatusCache>,
    commands: mpsc::Sender<DoorCommand>,
    host_queue: Arc<HostEventQueue>,
    config_dir: std::path::PathBuf,
    warnings: Vec<String>,
    history: Arc<Mutex<History>>,
}

impl CoreHandle {
    /// The bound loopback port (diagnostics/probes; clients read the endpoint
    /// files).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The latest cached status snapshot; never waits on the core thread.
    /// Elapsed time advances without a controller round trip while a take is
    /// active.
    pub fn snapshot(&self) -> StatusSnapshot {
        self.cache.snapshot()
    }

    /// Update the live addon capability/fallback state shown in status.
    pub fn set_live(&self, live: LiveStatus) {
        self.cache.set_live(live);
    }

    /// Non-fatal startup warnings (settings/history).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The history document shared with the controller (the controller owns
    /// the writer; session effects may clone this handle to append entries).
    pub fn history(&self) -> Arc<Mutex<History>> {
        self.history.clone()
    }

    /// A fresh blocking door client for this core, e.g. for settings get/set
    /// or status/quit from the UI. Reads the published endpoint files.
    pub fn door_client(&self) -> Result<DoorClient, DoorError> {
        DoorClient::from_dir(&self.config_dir)
    }

    /// Save or clear the main-window box through the running controller.
    /// Blocking, like the other settings/door operations; unknown settings keys
    /// are preserved and `window_box` is clamped/dropped by the suite rules.
    /// `Ok(Response)` carries the updated settings snapshot (or an error
    /// response when validation/writing fails).
    pub fn set_window_box(
        &self,
        window_box: Option<WindowBox>,
    ) -> Result<door::Response, DoorError> {
        self.door_client()?.set_window_box(window_box)
    }

    /// Non-blocking session commands for the tray/UI. The controller
    /// serializes them with door commands. Returns false if the queue is full
    /// or the core is shutting down.
    pub fn start(&self) -> bool {
        self.enqueue(Command::Start)
    }

    pub fn stop(&self) -> bool {
        self.enqueue(Command::Stop)
    }

    pub fn toggle(&self) -> bool {
        self.enqueue(Command::Toggle)
    }

    /// Cancel an in-progress local Whisper transcription on the user's
    /// request (non-blocking). The controller only accepts it while the
    /// selected engine is local (`whisper`) and the phase is `Finalising`.
    pub fn cancel_transcription(&self) -> bool {
        self.enqueue(Command::CancelTranscription)
    }

    /// Cancel an in-progress dictation without transcribing it (the overlay's
    /// right-hand X while listening). Accepted only while Connecting or
    /// Recording; finalising keeps the dedicated local cancel route.
    pub fn cancel_dictation(&self) -> bool {
        self.enqueue(Command::CancelDictation)
    }

    /// Retry the newest failed recording (non-blocking; same serialized queue
    /// as the door). Results are visible in the next status snapshot.
    pub fn retry_last(&self) -> bool {
        self.enqueue(Command::RetryLast)
    }

    /// Resume media held by the media driver immediately (non-blocking).
    pub fn media_resume(&self) -> bool {
        self.enqueue(Command::MediaResume)
    }

    /// Ask the running core to count or clear history through its door.
    /// Blocking; the T25 UI must call this off the GPUI foreground thread.
    /// `confirm = false` returns the count in `Response::history_entries`.
    pub fn history_clear(&self, confirm: bool) -> Result<door::Response, DoorError> {
        self.door_client()?.history_clear(confirm)
    }

    /// Re-paste the newest history entry or the selected `id` through the
    /// core's target-verified paste helper. Blocking; the T25 UI must call
    /// this off the GPUI foreground thread (after hiding its window and
    /// giving focus back to the external target). The result's `paste_outcome`
    /// is `committed`/`copied` and `note` is the safe message.
    pub fn paste_last(&self, id: Option<&str>) -> Result<door::Response, DoorError> {
        self.door_client()?.paste_last(id)
    }

    /// Last completed stop outcome (`committed`/`copied`/`nothing`), if any.
    pub fn last_outcome(&self) -> Option<String> {
        self.snapshot().last_outcome
    }

    /// Whether a retryable failed WAV exists.
    pub fn retry_available(&self) -> bool {
        self.snapshot().retry_available
    }

    /// Players currently held by the media driver (identity + mode).
    pub fn held_players(&self) -> Vec<door::HeldPlayerSummary> {
        self.snapshot().held_players
    }

    /// Enqueue a controller command. Only session/feedback commands are
    /// accepted here; settings/open/quit go through the door or
    /// [`CoreHandle::shutdown`].
    pub fn enqueue(&self, command: Command) -> bool {
        if !matches!(
            command,
            Command::Start
                | Command::Stop
                | Command::Toggle
                | Command::RetryLast
                | Command::MediaResume
                | Command::CancelTranscription
                | Command::CancelDictation
        ) {
            return false;
        }
        let (reply, reply_rx) = tokio::sync::oneshot::channel();
        let (finished, finished_rx) = tokio::sync::oneshot::channel();
        // The controller ignores reply/send failures for a host-enqueued
        // command; keep the finished sender alive until the send attempt ends.
        let sent = self
            .commands
            .try_send(DoorCommand {
                command,
                settings: None,
                id: None,
                confirm: false,
                window_box: None,
                reply,
                finished: finished_rx,
            })
            .is_ok();
        drop(reply_rx);
        drop(finished);
        sent
    }

    /// Drain every host-relayed event since the last poll: door open/quit,
    /// status changes and settings changes. Cheap and non-blocking.
    pub fn drain_host_events(&self) -> Vec<HostEvent> {
        self.host_queue.drain()
    }

    /// Drain only the host-level requests (open/quit) for the GPUI adapter;
    /// status/settings events are dropped here, so a host that wants them
    /// should use [`CoreHandle::drain_host_events`].
    pub fn take_host_requests(&self) -> Vec<HostRequest> {
        self.host_queue
            .drain()
            .into_iter()
            .filter_map(|event| match event {
                HostEvent::Open => Some(HostRequest::Open),
                HostEvent::Quit => Some(HostRequest::Quit),
                _ => None,
            })
            .collect()
    }

    /// Ask the core thread to stop without blocking. Pair with [`CoreHandle::wait`].
    pub fn request_shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    /// Block until the core thread finishes (after a door `quit` or
    /// [`CoreHandle::request_shutdown`]).
    pub fn wait(&self) {
        let join = self
            .join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(join) = join {
            let _ = join.join();
        }
    }

    /// The explicit quit path: stop capture, unpublish the door endpoint,
    /// release the instance lock and wait for the core thread. Blocking, but
    /// the host calls this once on explicit quit; a second call is a no-op.
    /// Takes `&self`, so an adapter can keep the handle in an `Arc` and call
    /// it from `CoreBackend::shutdown(&self)`.
    pub fn shutdown(&self) {
        self.request_shutdown();
        self.wait();
    }

    /// Whether the core thread has already exited.
    pub fn is_finished(&self) -> bool {
        self.join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for CoreHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl std::fmt::Debug for CoreHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CoreHandle")
            .field("port", &self.port)
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

#[allow(clippy::too_many_arguments)]
async fn core_thread_main<S: SessionControl>(
    mut session: S,
    env: Env,
    paths: Paths,
    settings: Settings,
    history: Arc<Mutex<History>>,
    host_events: Option<Sender<HostEvent>>,
    cache: Arc<door::StatusCache>,
    host_queue: Arc<HostEventQueue>,
    command_tx: mpsc::Sender<DoorCommand>,
    command_rx: mpsc::Receiver<DoorCommand>,
    shutdown_rx: watch::Receiver<bool>,
    lock: InstanceLock,
    ready_tx: std::sync::mpsc::Sender<Result<u16, ControlError>>,
    backends: RuntimeBackends,
) {
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(listener) => listener,
        Err(error) => {
            let _ = ready_tx.send(Err(ControlError::Door(error.to_string())));
            return;
        }
    };
    let port = match listener.local_addr() {
        Ok(address) => address.port(),
        Err(error) => {
            let _ = ready_tx.send(Err(ControlError::Door(error.to_string())));
            return;
        }
    };
    let token = match door::random_token() {
        Ok(token) => token,
        Err(error) => {
            let _ = ready_tx.send(Err(ControlError::Door(format!(
                "cannot generate the IPC bearer token: {error}"
            ))));
            return;
        }
    };
    if let Err(error) = door::publish_endpoint_in(&paths.config_dir, port, &token) {
        let _ = ready_tx.send(Err(ControlError::Publish(error.to_string())));
        return;
    }
    let controller_commands = command_tx.clone();
    let state = DoorState {
        token: token.clone(),
        cache: cache.clone(),
        commands: command_tx,
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let listener_task = door::spawn_accept_loop(listener, state);

    let media = backends.media.as_ref().map(|backend| {
        Media::with_backend_and_verify(&settings, &paths, backend.clone(), backends.media_verify)
    });
    if let Some(playback) = &backends.tones {
        // Session owns cue timing (listening/Finalising/failure); the
        // controller's configured backend overrides its default player.
        session.set_tone_player(TonePlayer::new(&paths, settings.tones, playback.clone()));
    }
    let mut controller = Controller {
        env,
        paths,
        settings,
        history,
        session,
        host_events,
        cache,
        host_queue,
        lock: Some(lock),
        port,
        token,
        last_status: None,
        media,
        media_engaged: false,
        media_resume_delay: backends.media_resume_delay,
        notifications: backends.notifications,
        commands: controller_commands,
        retry_available: false,
        last_notified_failure: None,
    };
    // Release a crash ticket, prune old recordings and compute the retry
    // flag/held-player summaries before publishing ready to the host.
    controller.startup_feedback().await;
    let _ = controller.refresh_status();
    let _ = ready_tx.send(Ok(port));
    controller.run(listener_task, command_rx, shutdown_rx).await;
}

/// Flatten control characters in an error sentence for a log line so one
/// failure cannot forge a second line. Only the error's own display text is
/// used: no key, transcript, prompt or audio content is added here.
fn loggable_error(error: &impl std::fmt::Display) -> String {
    error
        .to_string()
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

struct Controller<S: SessionControl> {
    env: Env,
    paths: Paths,
    settings: Settings,
    history: Arc<Mutex<History>>,
    session: S,
    host_events: Option<Sender<HostEvent>>,
    cache: Arc<door::StatusCache>,
    host_queue: Arc<HostEventQueue>,
    lock: Option<InstanceLock>,
    port: u16,
    token: String,
    last_status: Option<StatusSnapshot>,
    media: Option<Media>,
    media_engaged: bool,
    media_resume_delay: Duration,
    notifications: Option<Arc<dyn notify::Backend>>,
    commands: mpsc::Sender<DoorCommand>,
    retry_available: bool,
    last_notified_failure: Option<String>,
}

impl<S: SessionControl> Controller<S> {
    async fn run(
        mut self,
        listener_task: tokio::task::JoinHandle<()>,
        mut command_rx: mpsc::Receiver<DoorCommand>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut quit_requested = false;
        let mut media_tick = tokio::time::interval(Duration::from_millis(200));
        media_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        media_tick.tick().await;
        loop {
            let pumping = matches!(self.session.phase(), Phase::Recording | Phase::Finalising);
            enum Event {
                Command(Option<DoorCommand>),
                Pump(Result<Pump, SessionError>),
                Shutdown,
                MediaTick,
            }
            let event = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => Event::Shutdown,
                incoming = command_rx.recv() => Event::Command(incoming),
                result = self.session.pump(), if pumping => Event::Pump(result),
                _ = media_tick.tick(), if self.media.is_some() => Event::MediaTick,
            };
            match event {
                Event::Shutdown => break,
                Event::Command(None) => break,
                Event::Command(Some(command)) => {
                    let DoorCommand {
                        command,
                        settings,
                        id,
                        confirm,
                        window_box,
                        reply,
                        finished,
                    } = command;
                    let is_quit = command == Command::Quit;
                    let response = self
                        .handle_command(command, settings, id, confirm, window_box)
                        .await;
                    let _ = reply.send(response);
                    if is_quit {
                        // Wait until the connection task has written the reply
                        // before the runtime drops it; bounded so a stuck peer
                        // cannot hold exit forever.
                        let _ = tokio::time::timeout(door::QUIT_REPLY_TIMEOUT, finished).await;
                        quit_requested = true;
                        break;
                    }
                }
                Event::Pump(Ok(Pump::Finished)) => {
                    // A finalisation completed: commit/history/spool are done
                    // and the session entered Idle (a failure arrives as
                    // Event::Pump(Err) instead).
                    self.finish_take_feedback().await;
                    let _ = self.refresh_status();
                }
                Event::Pump(Ok(Pump::Finishing)) => {
                    // The provider drain completed. Finish the commit/injector/
                    // history/spool sequence outside the select loop so an
                    // incoming command cannot cancel it midway; the window is
                    // short (no provider wait remains).
                    loop {
                        match self.session.pump().await {
                            Ok(Pump::Finished) => {
                                self.finish_take_feedback().await;
                                let _ = self.refresh_status();
                                break;
                            }
                            Ok(Pump::Finishing | Pump::Continue) => continue,
                            Ok(Pump::SourceEnded) => break,
                            Err(error) => {
                                tracing::warn!("dictation stopped: {}", loggable_error(&error));
                                self.on_failure_feedback(&error.to_string()).await;
                                break;
                            }
                        }
                    }
                }
                Event::Pump(Ok(Pump::SourceEnded)) => {
                    // The source ended on its own (max session or a closed
                    // microphone). End capture outside the select loop so the
                    // stop cue and source close cannot be cancelled by an
                    // incoming command.
                    match self.session.stop_capture().await {
                        Ok(()) => {
                            self.schedule_media_release();
                            self.refresh_media_summaries().await;
                            let _ = self.refresh_status();
                        }
                        Err(error) => {
                            tracing::warn!(
                                "dictation could not finish: {}",
                                loggable_error(&error)
                            );
                            self.schedule_media_release();
                            self.prune_recordings();
                            self.refresh_media_summaries().await;
                            let status = self.refresh_status();
                            self.maybe_notify_failure(&error.to_string(), &status);
                        }
                    }
                }
                Event::Pump(Ok(Pump::Continue)) => {
                    let _ = self.refresh_status();
                }
                Event::Pump(Err(error)) => {
                    // Provider/OS error sentences are untrusted text for logging
                    // purposes; the UI/toast paths apply their own bounded
                    // sanitization; no key or transcript is added here.
                    tracing::warn!("dictation stopped: {}", loggable_error(&error));
                    self.on_failure_feedback(&error.to_string()).await;
                }
                Event::MediaTick => {
                    self.refresh_media_summaries().await;
                    let _ = self.refresh_status();
                }
            }
        }

        // Explicit quit already stopped capture, released media, unpublished
        // the endpoint and released the lock before replying. A host-side
        // shutdown (or a drop) still needs that cleanup here.
        if self.lock.is_some() {
            let _ = self.session.stop().await;
        }
        if let Some(media) = self.media.clone() {
            let _ = media.release(None).await;
        }
        self.prune_recordings();
        listener_task.abort();
        let _ = listener_task.await;
        door::unpublish_endpoint_in(&self.paths.config_dir, self.port, &self.token);
        self.lock.take();
        let host_sender = self.host_events.take();
        let host_queue = self.host_queue.clone();
        drop(self);
        if quit_requested {
            if let Some(sender) = host_sender {
                let _ = sender.send(HostEvent::Quit);
            }
            host_queue.push(HostEvent::Quit);
        }
    }

    async fn startup_feedback(&mut self) {
        if let Some(media) = self.media.clone() {
            // Recovery is cleanup and runs even when pause_media is false.
            let _ = media.recover().await;
            self.media_engaged = media.engaged();
        }
        self.prune_recordings();
        self.refresh_media_summaries().await;
    }

    fn prune_recordings(&mut self) {
        if let Err(error) = recovery::prune_now(&self.paths.recordings_dir) {
            tracing::warn!("could not prune recordings: {error}");
        }
    }

    fn update_retry_available(&mut self) {
        self.retry_available = recovery::retry_available(&self.paths.recordings_dir);
        self.cache.set_retry_available(self.retry_available);
    }

    async fn refresh_media_summaries(&mut self) {
        let summaries = match &self.media {
            Some(media) => media.summaries().await,
            None => Vec::new(),
        };
        self.cache.set_held_players(summaries);
    }

    fn schedule_media_release(&mut self) {
        if self.media_engaged {
            if let Some(media) = &self.media {
                media.release_after(self.media_resume_delay);
            }
            self.media_engaged = false;
        }
    }

    async fn finish_take_feedback(&mut self) {
        self.schedule_media_release();
        self.prune_recordings();
        self.last_notified_failure = None;
        self.refresh_media_summaries().await;
    }

    async fn on_failure_feedback(&mut self, message: &str) {
        self.schedule_media_release();
        self.prune_recordings();
        self.refresh_media_summaries().await;
        let status = self.refresh_status();
        self.maybe_notify_failure(message, &status);
    }

    fn maybe_notify_failure(&mut self, message: &str, status: &StatusSnapshot) {
        let Some(backend) = self.notifications.clone() else {
            return;
        };
        let key = match &status.spool {
            Some(spool) => format!("spool:{spool}"),
            None => format!("error:{}", message),
        };
        if self.last_notified_failure.as_deref() == Some(key.as_str()) {
            return;
        }
        self.last_notified_failure = Some(key);
        let commands = self.commands.clone();
        let message = message.to_string();
        tokio::spawn(async move {
            let supported = backend.actions_supported().await;
            let request = notify::Request::failure(&message, supported);
            match backend.notify(&request).await {
                Ok(notify::Outcome::Action(id)) if id == notify::RETRY_ACTION_ID => {
                    let (reply, reply_rx) = tokio::sync::oneshot::channel();
                    let (finished, finished_rx) = tokio::sync::oneshot::channel();
                    let sent = commands
                        .try_send(DoorCommand {
                            command: Command::RetryLast,
                            settings: None,
                            id: None,
                            confirm: false,
                            window_box: None,
                            reply,
                            finished: finished_rx,
                        })
                        .is_ok();
                    drop(reply_rx);
                    drop(finished);
                    if !sent {
                        tracing::warn!("failure notification Retry action could not be queued");
                    }
                }
                Ok(_) => {}
                Err(error) => tracing::warn!("failure notification skipped: {error}"),
            }
        });
    }

    fn refresh_status(&mut self) -> StatusSnapshot {
        let snapshot = self.session.status();
        self.cache.update(&snapshot);
        if !matches!(
            snapshot.phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        ) {
            self.update_retry_available();
        } else {
            self.cache.set_retry_available(self.retry_available);
        }
        self.cache.set_last_outcome(
            self.session
                .last_outcome()
                .map(|outcome| outcome.as_str().to_string()),
        );
        let status = self.cache.snapshot();
        let changed = self
            .last_status
            .as_ref()
            .is_none_or(|previous| status_changed(previous, &status));
        if changed {
            self.last_status = Some(status.clone());
            self.emit(HostEvent::Status(status.clone()));
        }
        status
    }

    fn emit(&self, event: HostEvent) {
        if let Some(sender) = &self.host_events {
            let _ = sender.send(event.clone());
        }
        self.host_queue.push(event);
    }

    fn settings_snapshot(&self) -> SettingsSnapshot {
        let key_present = crate::key::load(&self.paths, &self.env).present();
        SettingsSnapshot::new(&self.settings, &self.paths.settings_file, key_present)
    }

    fn apply_owned_settings(&self) {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        history.set_writes_enabled(self.settings.history);
    }

    async fn handle_command(
        &mut self,
        command: Command,
        settings: Option<BTreeMap<String, String>>,
        id: Option<String>,
        confirm: bool,
        window_box: Option<WindowBox>,
    ) -> door::Response {
        match command {
            Command::Ping => door::Response::pong(),
            Command::Status => door::Response::ok(self.refresh_status()),
            Command::Start => self.cmd_start(DictationVerb::Start).await,
            Command::Stop => self.cmd_stop().await,
            Command::Toggle => {
                if self.session.phase() == Phase::Recording {
                    self.cmd_stop().await
                } else {
                    self.cmd_start(DictationVerb::Toggle).await
                }
            }
            Command::Open => self.cmd_open(),
            Command::Quit => self.cmd_quit().await,
            Command::SettingsGet => door::Response::settings(self.settings_snapshot(), None),
            Command::SettingsSet => self.cmd_settings_set(settings.unwrap_or_default()).await,
            Command::RetryLast => self.cmd_retry_last().await,
            Command::MediaResume => self.cmd_media_resume().await,
            Command::CancelTranscription => self.cmd_cancel_transcription().await,
            Command::CancelDictation => self.cmd_cancel_dictation().await,
            Command::HistoryClear => self.cmd_history_clear(confirm),
            Command::PasteLast => self.cmd_paste_last(id).await,
            Command::WindowBox => self.cmd_window_box(window_box),
        }
    }

    fn cmd_window_box(&mut self, window_box: Option<WindowBox>) -> door::Response {
        // Geometry is state-only: clamp/drop by the suite window rules, save
        // the whole settings document atomically through the preserving store
        // (unknown keys survive), update the in-memory mirror only after a
        // successful write, then publish the new snapshot to the host.
        let mut candidate = self.settings.clone();
        candidate.window_box = window_box.and_then(WindowBox::sane);
        match candidate.save(&self.paths.settings_file) {
            Ok(()) => {
                self.settings = candidate;
                let snapshot = self.settings_snapshot();
                self.emit(HostEvent::Settings(snapshot.clone()));
                door::Response::settings(snapshot, None)
            }
            Err(error) => door::Response::error(error.to_string()),
        }
    }

    async fn cmd_start(&mut self, verb: DictationVerb) -> door::Response {
        let phase = self.session.phase();
        let starting = matches!(phase, Phase::Idle | Phase::Error);
        if starting {
            self.last_notified_failure = None;
            // Pause media and wait (bounded) for the pause confirmation before
            // capture starts, so the first words are not garbled.
            if let Some(media) = self.media.clone() {
                media.engage_and_wait(media::ENGAGE_WAIT).await;
                self.media_engaged = media.engaged();
                self.refresh_media_summaries().await;
            }
        }
        match self.session.start(verb).await {
            Ok(()) => door::Response::ok(self.refresh_status()),
            Err(error) => {
                let benign = matches!(error, SessionError::Busy | SessionError::NotStarted);
                if !benign {
                    tracing::warn!("dictation could not start: {}", loggable_error(&error));
                }
                if starting && !benign {
                    self.schedule_media_release();
                    self.prune_recordings();
                    self.refresh_media_summaries().await;
                    let status = self.refresh_status();
                    self.maybe_notify_failure(&error.to_string(), &status);
                } else if starting {
                    self.schedule_media_release();
                    let _ = self.refresh_status();
                } else {
                    let _ = self.refresh_status();
                }
                door::Response::error(error.to_string())
            }
        }
    }

    async fn cmd_stop(&mut self) -> door::Response {
        let phase = self.session.phase();
        let active = matches!(
            phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        );
        match self.session.stop_capture().await {
            Ok(()) => {
                if active {
                    self.schedule_media_release();
                    self.refresh_media_summaries().await;
                    // A background finalisation still owns the spool and
                    // outcome; prune/reset when its completion event arrives.
                    if self.session.phase() != Phase::Finalising {
                        self.prune_recordings();
                        self.last_notified_failure = None;
                    }
                }
                door::Response::ok(self.refresh_status())
            }
            Err(error) => {
                tracing::warn!("dictation could not finish: {}", loggable_error(&error));
                if active {
                    self.schedule_media_release();
                    self.prune_recordings();
                    self.refresh_media_summaries().await;
                    let status = self.refresh_status();
                    self.maybe_notify_failure(&error.to_string(), &status);
                }
                let _ = self.refresh_status();
                door::Response::error(error.to_string())
            }
        }
    }

    async fn cmd_retry_last(&mut self) -> door::Response {
        if matches!(
            self.session.phase(),
            Phase::Connecting | Phase::Recording | Phase::Finalising
        ) {
            return door::Response::error("stop the current dictation before retrying a recording");
        }
        let result = self.session.retry_last().await;
        if !result.text.trim().is_empty() {
            self.record_retry_history(&result);
        }
        self.prune_recordings();
        let status = self.refresh_status();
        if result.action == RetryAction::Failed {
            let message = result.error.clone().unwrap_or_else(|| result.line());
            tracing::warn!("retry-last failed: {}", loggable_error(&message));
            return door::Response::error(message);
        }
        door::Response::ok(status).with_note(result.line())
    }

    /// The overlay's right-hand X during a local `Transcribing…` card. Only a
    /// local Whisper finalisation is cancellable here: the cloud drain and
    /// every other phase keep their existing contracts. Cancelling discards
    /// the eventual transcript, drops pending injection without copying,
    /// removes the private WAV and returns the session to Idle immediately.
    async fn cmd_cancel_transcription(&mut self) -> door::Response {
        if self.settings.engine != settings::Engine::Whisper {
            return door::Response::error(
                "transcription can only be cancelled while the local Whisper model is selected",
            );
        }
        if self.session.phase() != Phase::Finalising {
            return door::Response::error("no local transcription is in progress");
        }
        let started = std::time::Instant::now();
        self.session.cancel_transcription().await;
        self.prune_recordings();
        let status = self.refresh_status();
        tracing::info!(
            "local transcription cancelled after {:.2}s",
            started.elapsed().as_secs_f64()
        );
        door::Response::ok(status).with_note("transcription cancelled")
    }

    /// The overlay's right-hand X while dictation is still in progress.
    /// Unlike Stop, this never drains or transcribes the buffered audio: it
    /// closes capture, drops pending injection without copying, deletes the
    /// private WAV and returns straight to Idle (where overlay mode shows its
    /// persistent microphone again). Finalising is not cancellable here;
    /// local finalisation keeps its dedicated route above.
    async fn cmd_cancel_dictation(&mut self) -> door::Response {
        if !matches!(self.session.phase(), Phase::Connecting | Phase::Recording) {
            return door::Response::error("no dictation is in progress to cancel");
        }
        let started = std::time::Instant::now();
        self.session.cancel_dictation().await;
        self.schedule_media_release();
        self.refresh_media_summaries().await;
        self.prune_recordings();
        self.last_notified_failure = None;
        let status = self.refresh_status();
        tracing::info!(
            "dictation cancelled after {:.2}s",
            started.elapsed().as_secs_f64()
        );
        door::Response::ok(status).with_note("dictation cancelled")
    }

    fn record_retry_history(&self, result: &RetryResult) {
        let now = crate::history::now_ms();
        let model = result
            .model
            .clone()
            .unwrap_or_else(|| self.settings.display_model());
        let language = if crate::whisper::is_local_model_id(&model) {
            self.settings.whisper_language.clone()
        } else {
            self.settings.language.clone()
        };
        let entry = crate::history::Entry::finished(
            model,
            language,
            result.text.clone(),
            result.duration,
            now,
        )
        .recovered(recovery::RETRY_SOURCE);
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Err(error) = history.append_with(
            entry,
            self.settings.history_retention_days,
            self.settings.history_retention_entries,
            now,
        ) {
            tracing::warn!("could not write recovered history: {error}");
        }
    }

    async fn cmd_media_resume(&mut self) -> door::Response {
        let released = match &self.media {
            Some(media) => media.release(None).await,
            None => false,
        };
        self.media_engaged = false;
        self.refresh_media_summaries().await;
        let status = self.refresh_status();
        door::Response::ok(status).with_note(if released {
            "media resumed"
        } else {
            "no media is being held"
        })
    }

    /// Count or clear the shared history document. Without confirmation the
    /// response carries the exact count in `history_entries` and changes
    /// nothing; with confirmation it saves the empty document atomically and
    /// reports zero. The T25 History view shares this lock, so its own reads/
    /// deletes cannot race the controller's write.
    fn cmd_history_clear(&mut self, confirm: bool) -> door::Response {
        let count = {
            let history = self
                .history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            history.len()
        };
        if !confirm {
            let status = self.refresh_status();
            return door::Response::ok(status)
                .with_history_entries(count)
                .with_note(format!("{count} history entries"));
        }
        let result = {
            let mut history = self
                .history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            history.clear()
        };
        if let Err(error) = result {
            return door::Response::error(format!("cannot clear the history: {error}"));
        }
        let status = self.refresh_status();
        door::Response::ok(status)
            .with_history_entries(0)
            .with_note("history cleared")
    }

    /// Re-paste the newest history entry, or the selected id, through the
    /// session's target-verified paste helper. The response note is safe (no
    /// transcript) and `paste_outcome` is `"committed"` or `"copied"`; errors
    /// are returned as `ok: false` without the transcript text.
    async fn cmd_paste_last(&mut self, id: Option<String>) -> door::Response {
        if matches!(
            self.session.phase(),
            Phase::Connecting | Phase::Recording | Phase::Finalising
        ) {
            return door::Response::error(
                "stop the current dictation before pasting a history entry",
            );
        }
        if id.as_deref().is_some_and(|id| id.trim().is_empty()) {
            return door::Response::error("paste_last needs a non-empty entry id");
        }
        let text = {
            let history = self
                .history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let selected = match id.as_deref() {
                None => history.entries().last(),
                Some(id) => history.entries().iter().rev().find(|entry| entry.id == id),
            };
            match selected {
                None => {
                    let message = match id.as_deref() {
                        None => "no transcript in the history yet".to_string(),
                        Some(id) => format!("no history entry with id `{id}`"),
                    };
                    return door::Response::error(message);
                }
                Some(entry) if entry.text.trim().is_empty() => {
                    return door::Response::error(format!(
                        "history entry `{}` has no text to paste",
                        entry.id
                    ));
                }
                Some(entry) => entry.text.clone(),
            }
        };
        match self.session.paste_history(&text).await {
            Ok(result) => {
                let outcome = result.outcome.as_str();
                let status = self.refresh_status();
                door::Response::ok(status)
                    .with_note(result.message)
                    .with_paste_outcome(outcome)
            }
            Err(error) => door::Response::error(error.to_string()),
        }
    }

    fn cmd_open(&mut self) -> door::Response {
        // The internal queue always receives the request; an external sink is
        // a best-effort mirror for hosts that prefer a channel.
        self.emit(HostEvent::Open);
        door::Response::ok(self.refresh_status()).with_note("open requested")
    }

    async fn cmd_quit(&mut self) -> door::Response {
        let stop_error = self.session.stop().await.err();
        // Explicit app quit gives paused media back immediately and retires
        // any crash ticket (even when pause_media is off).
        if let Some(media) = self.media.clone() {
            let _ = media.release(None).await;
        }
        self.media_engaged = false;
        self.prune_recordings();
        self.refresh_media_summaries().await;
        let status = self.refresh_status();
        // Make the quit visible before the reply: a client that just received
        // ok can rely on capture stopped, endpoint retired and lock released.
        door::unpublish_endpoint_in(&self.paths.config_dir, self.port, &self.token);
        self.lock.take();
        let mut response = door::Response::ok(status);
        if let Some(error) = stop_error {
            response = response.with_note(format!("quit with a stop error: {error}"));
        }
        response
    }

    async fn cmd_settings_set(&mut self, changes: BTreeMap<String, String>) -> door::Response {
        if changes.is_empty() {
            return door::Response::error("settings_set needs at least one value");
        }
        let active = matches!(
            self.session.phase(),
            Phase::Connecting | Phase::Recording | Phase::Finalising
        );
        if active && !changes.keys().all(|key| key == "keyterms") {
            return door::Response::error("stop the current dictation before changing settings");
        }
        match settings::apply_changes(&self.paths.settings_file, &changes) {
            Ok(new_settings) => {
                self.settings = new_settings;
                self.apply_owned_settings();
                let note = if active {
                    // Only keyterms may change mid-take: forward the new list
                    // to the live session (and its reconnect options).
                    let keyterms = self.settings.keyterms.clone();
                    match self.session.update_keyterms(&keyterms).await {
                        // A batch take finalises from a snapshot of the batch
                        // options; a keyterms edit after that point is saved for
                        // the next take instead of pretending it applied.
                        Ok(())
                            if self.settings.dictation_mode == settings::DictationMode::Batch
                                && self.session.phase() == Phase::Finalising =>
                        {
                            "saved; the batch take already started finalising"
                        }
                        Ok(()) => "saved and applied to the running take",
                        Err(_) => "saved; the running take kept its old terms",
                    }
                } else {
                    // Idle: push the whole settings document into the
                    // production session seams so the next take uses it
                    // (model/language/commit/VAD/keyterms/reconnect,
                    // max_session, router inject/hold/preedit/clipboard and
                    // effects history model/language/retention).
                    self.session.apply_settings(&self.settings);
                    if let Some(media) = &mut self.media {
                        media.set_enabled(self.settings.pause_media);
                    }
                    let _ = self.refresh_status();
                    "saved and applied"
                };
                let snapshot = self.settings_snapshot();
                self.emit(HostEvent::Settings(snapshot.clone()));
                door::Response::settings(snapshot, Some(note.to_string()))
            }
            Err(error) => door::Response::error(error.to_string()),
        }
    }
}

/// Compare status fields that matter for host notifications; elapsed times
/// change on every read and are deliberately ignored.
fn status_changed(previous: &StatusSnapshot, current: &StatusSnapshot) -> bool {
    previous.phase != current.phase
        || previous.model != current.model
        || previous.last_error != current.last_error
        || previous.last_transcript != current.last_transcript
        || previous.spool != current.spool
        || previous.live != current.live
        || previous.last_outcome != current.last_outcome
        || previous.retry_available != current.retry_available
        || previous.held_players != current.held_players
}

/// Convenience for a test or headless tool: start a core around a session with
/// a scratch or process environment.
pub fn start_for_env<S>(session: S, env: Env) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    start(session, ControlConfig::new(env))
}

/// A snapshot of a session, for callers that already have one (kept public so
/// adapters can build a [`StatusSnapshot`] without owning a core).
pub fn status_snapshot(snapshot: &SessionSnapshot, live: &LiveStatus) -> StatusSnapshot {
    StatusSnapshot::new(snapshot, live)
}
