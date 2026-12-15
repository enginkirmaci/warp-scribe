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
//! 2. run the one-time importer (T11) **before** loading settings;
//! 3. load settings (clamping/defaulting, never crashing on a broken file) and
//!    history (corrupt files are backed up by the history module);
//! 4. bind the loopback door inside the core thread and publish `ipc.token`
//!    first and `ipc.port` last;
//! 5. serve commands serialized in the run loop, with the shared status cache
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

use thiserror::Error;
use tokio::sync::{mpsc, watch};

use crate::door::{self, Command, DoorClient, DoorCommand, DoorError, DoorState, HostEventQueue};
use crate::history::History;
use crate::import::{self, ImportOptions, ImportOutcome};
use crate::inject::DictationVerb;
use crate::instance::InstanceLock;
use crate::paths::{Env, Paths};
use crate::session::{Phase, Pump, SessionControl, SessionError, Snapshot as SessionSnapshot};
use crate::settings::{self, Settings, SettingsSnapshot};

pub use crate::door::{
    Endpoint, HostEvent, HostRequest, LiveStatus, StatusSnapshot, endpoint, endpoint_in,
};

#[derive(Debug, Clone)]
pub struct ControlConfig {
    /// The process environment snapshot (HOME/XDG/key env); tests pass a
    /// scratch one and never touch the real user tree.
    pub env: Env,
    /// Optional external host-event sink. The handle always keeps its own
    /// bounded queue as well, so an adapter may drain either one.
    pub host_events: Option<Sender<HostEvent>>,
    /// The injected live addon capability/fallback state for status snapshots.
    pub live: LiveStatus,
    /// Explicitly allow replacing new settings with the old import; false is
    /// the first-use default and never overwrites an existing new file.
    pub confirm_import: bool,
}

impl ControlConfig {
    pub fn new(env: Env) -> Self {
        Self {
            env,
            host_events: None,
            live: LiveStatus::default(),
            confirm_import: false,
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

    pub fn confirm_import(mut self) -> Self {
        self.confirm_import = true;
        self
    }
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self::from_process()
    }
}

/// The prepared state after the first-use import and settings/history load.
/// `prepare` takes the instance lock first, loads settings/history, and lets a
/// host build its session from the loaded settings (with async work if it
/// needs it) before handing the same state to [`start_prepared`] without
/// running the importer twice. The carried lock is held for this whole window
/// and passed to the core thread at [`start_prepared`], so a racing second
/// launch fails with [`ControlError::AlreadyRunning`] before it can write an
/// import report, settings or history backup.
#[derive(Debug)]
pub struct PreparedCore {
    pub env: Env,
    pub paths: Paths,
    pub import: ImportOutcome,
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

fn build_prepared(env: &Env, paths: &Paths, confirm_import: bool) -> PreparedCore {
    // First-use import runs before settings are loaded. The importer itself is
    // one-time and refuses to overwrite existing new settings without explicit
    // confirmation.
    let import = if confirm_import {
        import::run(paths, env, &ImportOptions::confirmed())
    } else {
        import::import(paths, env)
    };
    let (settings, mut warnings, settings_error) = Settings::load_or_default(&paths.settings_file);
    if let Some(error) = settings_error {
        warnings.push(error);
    }
    if import.report.failed()
        && let Some(error) = import
            .report
            .parser_error
            .clone()
            .or_else(|| import.report.error.clone())
    {
        warnings.push(format!("old omarchy-scribe import: {error}"));
    }
    let (mut history, history_warnings) = History::open(&paths.history_file);
    warnings.extend(history_warnings);
    history.set_writes_enabled(settings.history);
    PreparedCore {
        env: env.clone(),
        paths: paths.clone(),
        import,
        settings,
        warnings,
        history: Arc::new(Mutex::new(history)),
        lock: None,
    }
}

/// Lock-first preparation: take the single-instance lock, then run the
/// one-time importer and load settings/history. A second launch fails with
/// [`ControlError::AlreadyRunning`] here, before the importer, settings or
/// history loader can touch any file. A host that needs async setup before
/// creating its session can call this, build the session, then call
/// [`start_prepared`] (which reuses the carried lock).
pub fn prepare(env: &Env, confirm_import: bool) -> Result<PreparedCore, ControlError> {
    let paths = Paths::discover(env).map_err(|error| ControlError::Paths(error.to_string()))?;
    let lock = InstanceLock::acquire(&paths.instance_lock_file)
        .map_err(|error| ControlError::Instance(error.to_string()))?;
    let Some(lock) = lock else {
        return Err(ControlError::AlreadyRunning);
    };
    let mut prepared = build_prepared(env, &paths, confirm_import);
    prepared.lock = Some(lock);
    Ok(prepared)
}

/// Start a core around an already-built session. The first-use import runs
/// before settings are loaded and before the session is handed to the core.
pub fn start<S>(session: S, config: ControlConfig) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    start_with(config, |_, _, _| session)
}

/// Like [`start`], but builds the session from the imported/loaded settings,
/// paths and environment after the instance lock and importer ran.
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
    let prepared = build_prepared(&config.env, &paths, config.confirm_import);
    let session = build(&prepared.settings, &prepared.paths, &prepared.env);
    start_prepared_inner(session, prepared, config.host_events, config.live, lock)
}

/// Start a core from a lock-first [`PreparedCore`]: takes over the instance
/// lock that `prepare` acquired and carried (a second core was already refused
/// there), binds and publishes the door and serves on a dedicated thread. The
/// importer does not run again here; a second startup with a previous report
/// or existing new settings leaves them untouched unless [`prepare`] was
/// called with confirmation.
pub fn start_prepared<S>(
    session: S,
    mut prepared: PreparedCore,
    host_events: Option<Sender<HostEvent>>,
    live: LiveStatus,
) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    let lock = prepared.lock.take().ok_or_else(|| {
        ControlError::Startup(
            "the prepared core does not hold the instance lock; call prepare() first".to_string(),
        )
    })?;
    start_prepared_inner(session, prepared, host_events, live, lock)
}

fn start_prepared_inner<S>(
    session: S,
    prepared: PreparedCore,
    host_events: Option<Sender<HostEvent>>,
    live: LiveStatus,
    lock: InstanceLock,
) -> Result<CoreHandle, ControlError>
where
    S: SessionControl + Send + 'static,
{
    let PreparedCore {
        env,
        paths,
        import,
        settings,
        warnings,
        history,
        lock: _,
    } = prepared;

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
    let handle_import = import;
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
        import: handle_import,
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
    import: ImportOutcome,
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

    /// The one-time importer outcome from startup (readable for onboarding).
    pub fn import_outcome(&self) -> &ImportOutcome {
        &self.import
    }

    /// Non-fatal startup warnings (settings/history/import).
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

    /// Enqueue a session command (`start`, `stop` or `toggle`). Other
    /// commands are refused here; settings/open/quit go through the door or
    /// [`CoreHandle::shutdown`].
    pub fn enqueue(&self, command: Command) -> bool {
        if !matches!(command, Command::Start | Command::Stop | Command::Toggle) {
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
    session: S,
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
    let token = door::random_token();
    if let Err(error) = door::publish_endpoint_in(&paths.config_dir, port, &token) {
        let _ = ready_tx.send(Err(ControlError::Publish(error.to_string())));
        return;
    }
    let state = DoorState {
        token: token.clone(),
        cache: cache.clone(),
        commands: command_tx,
        active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let listener_task = door::spawn_accept_loop(listener, state);
    let _ = ready_tx.send(Ok(port));

    let controller = Controller {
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
    };
    controller.run(listener_task, command_rx, shutdown_rx).await;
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
}

impl<S: SessionControl> Controller<S> {
    async fn run(
        mut self,
        listener_task: tokio::task::JoinHandle<()>,
        mut command_rx: mpsc::Receiver<DoorCommand>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let _ = self.refresh_status();
        let mut quit_requested = false;
        loop {
            let recording = self.session.phase() == Phase::Recording;
            enum Event {
                Command(Option<DoorCommand>),
                Pump(Result<Pump, SessionError>),
                Shutdown,
            }
            let event = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => Event::Shutdown,
                incoming = command_rx.recv() => Event::Command(incoming),
                result = self.session.pump(), if recording => Event::Pump(result),
            };
            match event {
                Event::Shutdown => break,
                Event::Command(None) => break,
                Event::Command(Some(command)) => {
                    let DoorCommand {
                        command,
                        settings,
                        reply,
                        finished,
                    } = command;
                    let is_quit = command == Command::Quit;
                    let response = self.handle_command(command, settings).await;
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
                Event::Pump(Ok(_)) => {
                    let _ = self.refresh_status();
                }
                Event::Pump(Err(error)) => {
                    tracing::warn!("dictation stopped: {error}");
                    let _ = self.refresh_status();
                }
            }
        }

        // Explicit quit already stopped capture, unpublished the endpoint and
        // released the lock before replying. A host-side shutdown (or a drop)
        // still needs that cleanup here.
        if self.lock.is_some() {
            let _ = self.session.stop().await;
        }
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

    fn refresh_status(&mut self) -> StatusSnapshot {
        let snapshot = self.session.status();
        self.cache.update(&snapshot);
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
        }
    }

    async fn cmd_start(&mut self, verb: DictationVerb) -> door::Response {
        match self.session.start(verb).await {
            Ok(()) => door::Response::ok(self.refresh_status()),
            Err(error) => {
                let _ = self.refresh_status();
                door::Response::error(error.to_string())
            }
        }
    }

    async fn cmd_stop(&mut self) -> door::Response {
        match self.session.stop().await {
            Ok(_) => door::Response::ok(self.refresh_status()),
            Err(error) => {
                let _ = self.refresh_status();
                door::Response::error(error.to_string())
            }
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
