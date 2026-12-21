// SPDX-License-Identifier: MIT
//
// Portions of this module are derived from omarchy-scribe's session state
// machine (MIT, Copyright (c) 2026 Scribe contributors); see LICENSE/NOTICE.
//! The dictation state machine.
//!
//! One session: open the microphone, connect, flush up to two seconds of
//! pre-roll, stream chunks, inject committed text in order, drain on stop, and
//! delete (or keep, on failure) the private WAV spool. No IPC here; the
//! controller drives [`Session::pump`] until `stop` is requested. Effects
//! (media, history, UI, tones) are [`SessionEffects`] hooks so tests run
//! headless.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::audio::{AudioError, PRE_ROLL_CHUNKS, PreRoll, PwRecord, SoundSource};
use crate::fcitx::AddonClient;
use crate::inject::{
    DictationVerb, InjectError, Notifier, PasteHistoryResult, PasteSink, Router, StartOutcome,
    StopOutcome, WindowProbe,
};
use crate::key::ApiKey;
use crate::paths::Paths;
use crate::provider::{
    BatchError, BatchOptions, BatchTranscript, EngineProvider, LiveOptions, LiveSession,
    ProviderError, ScribeProvider, TranscriptEvent, TranscriptionProvider,
};
use crate::recovery::{Delivery, RetryAction, RetryBackend, RetryOptions, RetryResult};
use crate::settings::{DictationMode, Engine, Settings};
use crate::spool::{Spool, SpoolError, TakeOutcome, settle_path};
use crate::tones::{Cue, TonePlayer};
use crate::whisper::{WhisperConfig, is_local_model_id};

/// The cap on the pre-roll window (and the reconnect gap replay): two seconds
/// of 100 ms chunks.
pub const MAX_PRE_ROLL_CHUNKS: usize = PRE_ROLL_CHUNKS;
/// The local Whisper model loads in-process before the live session exists.
/// Keep up to two minutes of audio captured during that connect so the first
/// words are replayed to Whisper once it is ready instead of being evicted by
/// the cloud-tuned two-second ring. This is only the connect replay bound; the
/// local model's own segmentation and preview windows are unchanged.
pub const LOCAL_CONNECT_PRE_ROLL_CHUNKS: usize = 1_200;
/// How many times one take may re-open its socket before it gives up.
pub const MAX_RECONNECTS: usize = 2;
/// How long one reconnect (connect + `session_started`) may take.
pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Audio captured while the socket is down, replayed after it returns.
pub const GAP_CHUNKS: usize = PRE_ROLL_CHUNKS;
/// `previous_text` works best under 50 characters, per the API docs.
pub const CONTEXT_CHARS: usize = crate::provider::RECONNECT_CONTEXT_CHARS;
/// The extra second the session allows on top of the provider's own bounded
/// drain before it declares the drain timed out and keeps the WAV for retry.
pub const DRAIN_GRACE: Duration = Duration::from_secs(1);
/// The local Whisper engine runs CPU inference on one worker: the final
/// segment of a take (plus any preview or queued final ahead of it) normally
/// takes several seconds, so the cloud-tuned drain bound would time out every
/// local take. Leave generous room for the stop flush to finish; a timeout
/// still fails the take and keeps its WAV for retry.
pub const LOCAL_DRAIN_TIMEOUT: Duration = Duration::from_secs(120);

/// The session's stop-drain bound for the selected engine.
fn drain_timeout_for(settings: &Settings) -> Duration {
    match settings.engine {
        Engine::Whisper => LOCAL_DRAIN_TIMEOUT,
        Engine::ElevenLabs => crate::provider::DRAIN_TIMEOUT + DRAIN_GRACE,
    }
}

/// The pre-roll replay ring for a connection that uses `model`: the cloud
/// engine keeps the two-second cap, while the in-process local model keeps all
/// audio captured while it loads (bounded to two minutes) so a first take is
/// not silently truncated before Whisper starts listening.
fn connect_pre_roll(model: &str) -> PreRoll {
    if is_local_model_id(model) {
        PreRoll::with_capacity(LOCAL_CONNECT_PRE_ROLL_CHUNKS)
    } else {
        PreRoll::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Connecting,
    Recording,
    Finalising,
    Error,
}

impl Phase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Recording => "recording",
            Self::Finalising => "finalising",
            Self::Error => "error",
        }
    }
}

impl std::fmt::Display for Phase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The snapshot the CLI/UI/door read. `spool` is the path of a take whose WAV
/// is still on disk: the current take while recording, or a failed take kept
/// for `retry-last`. Successful and empty takes clear it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub phase: Phase,
    pub elapsed: Duration,
    pub phase_elapsed: Duration,
    pub model: String,
    pub last_error: Option<String>,
    pub last_transcript: Option<String>,
    pub spool: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pump {
    Continue,
    Finished,
    /// The provider drain completed and stored the tail; the next pump call
    /// performs the finish steps (commit, injector stop, history, spool).
    Finishing,
    /// The capture source ended on its own (for example the max-session
    /// limit). The controller ends capture outside its select loop so the
    /// stop cue and source close cannot be cancelled by an incoming command.
    SourceEnded,
}

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("a dictation session is already running")]
    Busy,
    #[error("no session is running")]
    NotStarted,
    #[error(transparent)]
    Spool(#[from] SpoolError),
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Batch(#[from] BatchError),
    #[error(transparent)]
    Inject(#[from] InjectError),
    #[error("the realtime connection closed before it started")]
    Closed,
    #[error("the realtime drain did not finish within {0:?}")]
    DrainTimeout(Duration),
    #[error("the finalisation task failed: {0}")]
    Finalisation(String),
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub model: String,
    /// Live streaming dictation (default) or record-then-batch dictation.
    pub mode: DictationMode,
    /// Send the last 50 characters as `previous_text` when reconnecting.
    pub reconnect_context: bool,
    pub recordings_dir: PathBuf,
    pub heartbeat: Duration,
    /// Hard bound on the provider drain at stop; a timeout fails the take and
    /// keeps its WAV for retry instead of hanging the session.
    pub drain_timeout: Duration,
    /// Cue player owned by the session so start/stop/error play at the old
    /// lifecycle points (start after the source opens before provider connect,
    /// stop on entering Finalising before the drain, error on failure).
    /// `None` disables cues (fake sessions/tests).
    pub cue_player: Option<TonePlayer>,
}

impl SessionConfig {
    pub fn from_settings(settings: &Settings, paths: &Paths) -> Self {
        Self {
            model: settings.display_model(),
            mode: settings.dictation_mode,
            reconnect_context: settings.reconnect_context,
            recordings_dir: paths.recordings_dir.clone(),
            heartbeat: Duration::from_secs(2),
            drain_timeout: drain_timeout_for(settings),
            cue_player: Some(TonePlayer::new(
                paths,
                settings.tones,
                Arc::new(crate::tones::SystemPlayback),
            )),
        }
    }

    /// Apply live settings without changing where recordings are spooled or
    /// the heartbeat cadence. Cue playback follows `tones` immediately.
    pub fn apply_settings(&mut self, settings: &Settings) {
        self.model = settings.display_model();
        self.mode = settings.dictation_mode;
        self.reconnect_context = settings.reconnect_context;
        self.drain_timeout = drain_timeout_for(settings);
        if let Some(player) = &mut self.cue_player {
            player.set_enabled(settings.tones);
        }
    }
}

pub trait SourceFactory {
    type Source: SoundSource;
    fn open(&mut self) -> Result<Self::Source, AudioError>;
    /// Apply settings for the next take. Only called while idle.
    fn apply_settings(&mut self, _settings: &Settings) {}
}

/// The production PipeWire source. `max_session` is passed to `pw-record`'s
/// wrapper so a long take ends at the configured limit even if the key was
/// not released.
pub struct PwRecordFactory {
    pub max_session: Option<Duration>,
}

impl PwRecordFactory {
    pub fn new(max_session: Option<Duration>) -> Self {
        Self { max_session }
    }

    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            max_session: Some(Duration::from_secs(settings.max_session_secs.max(1))),
        }
    }
}

impl SourceFactory for PwRecordFactory {
    type Source = PwRecord;

    fn open(&mut self) -> Result<Self::Source, AudioError> {
        PwRecord::spawn(self.max_session)
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.max_session = Some(Duration::from_secs(settings.max_session_secs.max(1)));
    }
}

/// The production Windows WASAPI source factory. The concrete source owns
/// device setup on its capture worker; a missing/unplugged endpoint surfaces
/// as a normal take error on first read and keeps the failed-take recovery
/// semantics. Configuration uses the same `max_session_secs` setting as Linux.
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct WasapiFactory {
    pub max_session: Option<Duration>,
}

#[cfg(windows)]
impl WasapiFactory {
    pub fn new(max_session: Option<Duration>) -> Self {
        Self { max_session }
    }

    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            max_session: Some(Duration::from_secs(settings.max_session_secs.max(1))),
        }
    }
}

#[cfg(windows)]
impl SourceFactory for WasapiFactory {
    type Source = crate::audio_windows::WasapiSource;

    fn open(&mut self) -> Result<Self::Source, AudioError> {
        crate::audio_windows::WasapiSource::open(self.max_session)
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.max_session = Some(Duration::from_secs(settings.max_session_secs.max(1)));
    }
}

#[allow(async_fn_in_trait)]
pub trait Transcriber: Send + 'static {
    async fn send_audio(&mut self, samples: &[i16]) -> Result<(), ProviderError>;
    async fn next_event(&mut self) -> Result<Option<TranscriptEvent>, ProviderError>;
    /// Boxed so the drain can run in its own task while the controller keeps
    /// answering commands (and so a slow local final never blocks `stop`).
    fn stop_and_drain<'a>(
        &'a mut self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<String>, ProviderError>> + Send + 'a>,
    >;
    /// Replace the keyterm list of a live session, without reconnecting.
    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), ProviderError>;
    async fn close(&mut self);
}

impl Transcriber for Box<dyn LiveSession> {
    async fn send_audio(&mut self, samples: &[i16]) -> Result<(), ProviderError> {
        LiveSession::send_audio(self.as_mut(), samples).await
    }

    async fn next_event(&mut self) -> Result<Option<TranscriptEvent>, ProviderError> {
        LiveSession::next_event(self.as_mut()).await
    }

    fn stop_and_drain<'a>(
        &'a mut self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<String>, ProviderError>> + Send + 'a>,
    > {
        LiveSession::stop_and_drain(self.as_mut())
    }

    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), ProviderError> {
        LiveSession::update_keyterms(self.as_mut(), keyterms).await
    }

    async fn close(&mut self) {
        LiveSession::close(self.as_mut()).await;
    }
}

#[allow(async_fn_in_trait)]
pub trait Connector {
    type Client: Transcriber;
    async fn connect(&mut self) -> Result<Self::Client, ProviderError>;
    /// Re-open the socket with the tail of the transcript as context.
    async fn reconnect(
        &mut self,
        previous_text: Option<String>,
    ) -> Result<Self::Client, ProviderError>;
    /// Keep the settings a later reconnect would use in step with a live
    /// `keyterms` edit.
    fn set_keyterms(&mut self, _keyterms: &[String]) {}
    /// Apply settings for the next take/reconnect. Only called while idle.
    fn apply_settings(&mut self, _settings: &Settings) {}
    /// Batch-transcribe one failed WAV for retry-last. The default keeps test
    /// connectors without a batch path honest.
    async fn transcribe_batch(
        &mut self,
        _file_name: &str,
        _wav: &[u8],
    ) -> Result<BatchTranscript, BatchError> {
        Err(BatchError::BadResponse)
    }
    /// A self-contained batch transcription of one recorded WAV for the
    /// current take. The returned future owns the provider handle, key and
    /// batch options, so the session can await it in its background
    /// finalisation task while commands keep being answered.
    fn batch_task(&mut self, _file_name: String, _wav: Vec<u8>) -> BatchTask {
        Box::pin(async { Err(BatchError::BadResponse) })
    }
}

/// The owned future returned by [`Connector::batch_task`].
pub type BatchTask = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<BatchTranscript, BatchError>> + Send + 'static>,
>;

/// The production connector over the provider seam. It holds an
/// `Arc<dyn TranscriptionProvider>` so tests and future providers inject the
/// same way; the session never sees Scribe wire types.
pub struct RealtimeConnector {
    provider: Arc<dyn TranscriptionProvider>,
    options: LiveOptions,
    batch: BatchOptions,
    key: Option<ApiKey>,
}

impl RealtimeConnector {
    pub fn new(
        provider: Arc<dyn TranscriptionProvider>,
        options: LiveOptions,
        key: Option<ApiKey>,
    ) -> Self {
        let batch = BatchOptions::from_live_options(&options);
        Self::from_parts(provider, options, batch, key)
    }

    fn from_parts(
        provider: Arc<dyn TranscriptionProvider>,
        options: LiveOptions,
        batch: BatchOptions,
        key: Option<ApiKey>,
    ) -> Self {
        Self {
            provider,
            options,
            batch,
            key,
        }
    }

    fn from_settings_parts(
        settings: &Settings,
        provider: Arc<dyn TranscriptionProvider>,
        key: Option<ApiKey>,
    ) -> Self {
        provider.set_whisper_language(Some(settings.whisper_language.clone()));
        provider.set_whisper_config(WhisperConfig::from_settings(settings));
        Self::from_parts(
            provider,
            LiveOptions::from_settings(settings),
            BatchOptions::from_settings(settings),
            key,
        )
    }

    pub fn with_provider<P: TranscriptionProvider + 'static>(
        provider: P,
        options: LiveOptions,
        key: Option<ApiKey>,
    ) -> Self {
        Self::new(Arc::new(provider), options, key)
    }

    pub fn from_settings(
        settings: &Settings,
        provider: Arc<dyn TranscriptionProvider>,
        key: Option<ApiKey>,
    ) -> Self {
        Self::from_settings_parts(settings, provider, key)
    }

    pub fn from_settings_with_provider<P: TranscriptionProvider + 'static>(
        settings: &Settings,
        provider: P,
        key: Option<ApiKey>,
    ) -> Self {
        Self::from_settings_parts(settings, Arc::new(provider), key)
    }

    /// The production Scribe connector for a settings document.
    pub fn scribe(settings: &Settings, key: Option<ApiKey>) -> Self {
        let provider: Arc<dyn TranscriptionProvider> = Arc::new(ScribeProvider::new());
        provider.set_whisper_language(Some(settings.whisper_language.clone()));
        provider.set_whisper_config(WhisperConfig::from_settings(settings));
        Self::from_parts(
            provider,
            LiveOptions::from_settings(settings),
            BatchOptions::from_settings(settings),
            key,
        )
    }

    /// The production engine-aware connector: Scribe or the local Whisper
    /// Medium model according to `settings.engine`, with the retry fallback
    /// flag carried in the options.
    pub fn for_engine(settings: &Settings, paths: &Paths, key: Option<ApiKey>) -> Self {
        Self::from_settings_parts(
            settings,
            Arc::new(EngineProvider::new(paths.models_dir.clone())),
            key,
        )
    }

    pub fn options(&self) -> &LiveOptions {
        &self.options
    }
}

impl Connector for RealtimeConnector {
    type Client = Box<dyn LiveSession>;

    async fn connect(&mut self) -> Result<Self::Client, ProviderError> {
        self.provider
            .connect_live(&self.options, self.key.as_ref(), None)
            .await
    }

    async fn reconnect(
        &mut self,
        previous_text: Option<String>,
    ) -> Result<Self::Client, ProviderError> {
        self.provider
            .connect_live(&self.options, self.key.as_ref(), previous_text)
            .await
    }

    fn set_keyterms(&mut self, keyterms: &[String]) {
        self.options.keyterms = keyterms.to_vec();
        self.batch.keyterms = keyterms.to_vec();
    }

    fn apply_settings(&mut self, settings: &Settings) {
        // Provider and key stay; the next connect/reconnect reads the new
        // language/model/commit/VAD/keyterms/provider options.
        self.provider
            .set_whisper_language(Some(settings.whisper_language.clone()));
        self.provider
            .set_whisper_config(WhisperConfig::from_settings(settings));
        self.options = LiveOptions::from_settings(settings);
        self.batch = BatchOptions::from_settings(settings);
    }

    async fn transcribe_batch(
        &mut self,
        file_name: &str,
        wav: &[u8],
    ) -> Result<BatchTranscript, BatchError> {
        // Retry-last may use the verified local model when fallback_to_local
        // is enabled; this connector's own batch tasks never do.
        let mut options = self.batch.clone();
        options.local_fallback = self.options.fallback_to_local;
        self.provider
            .transcribe_batch(file_name, wav, self.key.as_ref(), &options)
            .await
    }

    fn batch_task(&mut self, file_name: String, wav: Vec<u8>) -> BatchTask {
        let provider = Arc::clone(&self.provider);
        let options = self.batch.clone();
        let key = self.key.clone();
        Box::pin(async move {
            provider
                .transcribe_batch(&file_name, &wav, key.as_ref(), &options)
                .await
        })
    }
}

#[allow(async_fn_in_trait)]
pub trait SessionInjector {
    async fn start(&mut self, verb: DictationVerb) -> Result<StartOutcome, InjectError>;
    async fn partial(&mut self, text: &str) -> Result<(), InjectError>;
    async fn commit(&mut self, text: &str) -> Result<(), InjectError>;
    async fn stop(&mut self) -> Result<StopOutcome, InjectError>;
    async fn cancel(&mut self);
    async fn abort(&mut self) -> Result<(), InjectError>;
    /// Apply injection settings for the next take. Only called while idle.
    fn apply_settings(&mut self, _settings: &Settings) {}
    /// Deliver recovered text at most once for retry-last.
    async fn deliver_recovered(&mut self, _text: &str) -> Result<StopOutcome, InjectError> {
        Err(InjectError::Paste(
            "recovered delivery is unavailable".to_string(),
        ))
    }
    /// Re-paste one history entry at most once (target-verified token commit,
    /// clipboard copy fallback). Used by the T34/T25 history paste helper.
    async fn paste_history(&mut self, _text: &str) -> Result<PasteHistoryResult, InjectError> {
        Err(InjectError::Paste(
            "history re-paste is unavailable".to_string(),
        ))
    }
}

impl<A, W, P, N> SessionInjector for Router<A, W, P, N>
where
    A: AddonClient,
    W: WindowProbe,
    P: PasteSink,
    N: Notifier,
{
    async fn start(&mut self, verb: DictationVerb) -> Result<StartOutcome, InjectError> {
        Router::start(self, verb).await
    }

    async fn partial(&mut self, text: &str) -> Result<(), InjectError> {
        Router::partial(self, text).await
    }

    async fn commit(&mut self, text: &str) -> Result<(), InjectError> {
        Router::commit(self, text).await
    }

    async fn stop(&mut self) -> Result<StopOutcome, InjectError> {
        Router::stop(self).await
    }

    async fn cancel(&mut self) {
        Router::cancel(self).await;
    }

    async fn abort(&mut self) -> Result<(), InjectError> {
        Router::abort(self).await
    }

    fn apply_settings(&mut self, settings: &Settings) {
        Router::set_inject_settings(self, crate::inject::InjectSettings::from(settings));
    }

    async fn deliver_recovered(&mut self, text: &str) -> Result<StopOutcome, InjectError> {
        Router::deliver_recovered(self, text).await
    }

    async fn paste_history(&mut self, text: &str) -> Result<PasteHistoryResult, InjectError> {
        Router::paste_history(self, text).await
    }
}

#[allow(async_fn_in_trait)]
pub trait SessionEffects {
    async fn listening(&mut self);
    /// Called once before the microphone opens: stop whatever would bleed into
    /// the first words (media pause). The default does nothing.
    async fn before_recording(&mut self) {}
    async fn partial(&mut self, text: &str);
    async fn transcribing(&mut self);
    async fn done(&mut self);
    /// Record a finished dictation in history, when it is enabled.
    ///
    /// Called once per session that produced text, before `done`. A fake
    /// effects value has no history, so the default is a no-op.
    async fn history(&mut self, _text: &str, _duration: Duration) {}
    async fn no_speech(&mut self);
    async fn error(&mut self, message: &str);
    async fn heartbeat(&mut self);
    /// Fold one captured chunk into the animated overlay's voice meter.
    /// A fake effects value has no meter, so the default is a no-op.
    async fn level(&mut self, _chunk: &[i16]) {}
    /// Push the UI state after a phase or transcript change. A fake effects
    /// value has no surface, so the default is a no-op.
    async fn panel(&mut self, _snapshot: &Snapshot) {}
    /// Apply settings owned by the effects (history model/language/retention,
    /// future media/tones/UI state). Only called while idle.
    fn apply_settings(&mut self, _settings: &Settings) {}
}

/// The object the controller/daemon drives. Implemented by [`Session`] for
/// production and by a small fake in controller tests.
#[allow(async_fn_in_trait)]
pub trait SessionControl {
    async fn start(&mut self, verb: DictationVerb) -> Result<(), SessionError>;
    async fn pump(&mut self) -> Result<Pump, SessionError>;
    /// End capture and return while the take finalises in the background.
    /// Fakes without a background task fall back to the synchronous `stop`.
    async fn stop_capture(&mut self) -> Result<(), SessionError> {
        self.stop().await.map(|_| ())
    }
    async fn stop(&mut self) -> Result<Snapshot, SessionError>;
    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), SessionError>;
    async fn cancel(&mut self);
    /// Abort a local Whisper finalisation on the user's request. The default
    /// falls back to the full take cancel for scripted sessions.
    async fn cancel_transcription(&mut self) {
        self.cancel().await;
    }
    /// Abort a take that is still capturing (the overlay's dictation X).
    async fn cancel_dictation(&mut self) {
        self.cancel().await;
    }
    async fn abort_connecting(&mut self);
    fn status(&self) -> Snapshot;
    fn phase(&self) -> Phase;
    /// Apply saved settings to the session for the next take. Only called
    /// while no take is active; sync because it only swaps owned config.
    fn apply_settings(&mut self, _settings: &Settings) {}
    /// Outcome of the last completed stop (`committed`/`copied`/`nothing`), for
    /// the status contract; `None` before any completion or after a failure.
    fn last_outcome(&self) -> Option<StopOutcome> {
        None
    }
    /// Retry the newest failed WAV through this session's provider/injector
    /// seams. The default has no recovery path (a fake session in tests may
    /// script its own result).
    async fn retry_last(&mut self) -> RetryResult {
        RetryResult::no_take()
    }
    /// Re-paste one history entry at most once with the session's own
    /// target/token/clipboard seams. Fakes may script their own result.
    async fn paste_history(&mut self, _text: &str) -> Result<PasteHistoryResult, InjectError> {
        Err(InjectError::Paste(
            "history re-paste is unavailable".to_string(),
        ))
    }
    /// Install/override the session-owned cue player. Used by the controller
    /// to inject a fake or production playback backend; Session already gets a
    /// production player from `SessionConfig::from_settings`.
    fn set_tone_player(&mut self, _player: TonePlayer) {}
}

impl<F, C, I, E> SessionControl for Session<F, C, I, E>
where
    F: SourceFactory,
    C: Connector,
    C::Client: Send + 'static,
    I: SessionInjector,
    E: SessionEffects,
{
    async fn start(&mut self, verb: DictationVerb) -> Result<(), SessionError> {
        Session::start(self, verb).await
    }

    async fn pump(&mut self) -> Result<Pump, SessionError> {
        Session::pump(self).await
    }

    async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        Session::stop(self).await
    }

    async fn stop_capture(&mut self) -> Result<(), SessionError> {
        Session::stop_capture(self).await
    }

    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), SessionError> {
        Session::update_keyterms(self, keyterms).await
    }

    async fn cancel(&mut self) {
        Session::cancel(self).await;
    }

    async fn cancel_transcription(&mut self) {
        Session::cancel_transcription(self).await;
    }

    async fn cancel_dictation(&mut self) {
        Session::cancel_dictation(self).await;
    }

    async fn abort_connecting(&mut self) {
        Session::abort_connecting(self).await;
    }

    fn status(&self) -> Snapshot {
        Session::status(self)
    }

    fn phase(&self) -> Phase {
        Session::phase(self)
    }

    fn apply_settings(&mut self, settings: &Settings) {
        Session::apply_settings(self, settings);
    }

    fn last_outcome(&self) -> Option<StopOutcome> {
        Session::last_outcome(self)
    }

    async fn retry_last(&mut self) -> RetryResult {
        Session::retry_last(self).await
    }

    async fn paste_history(&mut self, text: &str) -> Result<PasteHistoryResult, InjectError> {
        Session::paste_history(self, text).await
    }

    fn set_tone_player(&mut self, player: TonePlayer) {
        Session::set_tone_player(self, player);
    }
}

/// Adapter from a live session's connector/injector to the retry seam.
struct SessionRetry<'a, C, I>
where
    C: Connector,
    I: SessionInjector,
{
    connector: &'a mut C,
    injector: &'a mut I,
}

impl<C, I> RetryBackend for SessionRetry<'_, C, I>
where
    C: Connector,
    I: SessionInjector,
{
    async fn transcribe(
        &mut self,
        file_name: &str,
        wav: &[u8],
    ) -> Result<BatchTranscript, BatchError> {
        self.connector.transcribe_batch(file_name, wav).await
    }

    async fn deliver(&mut self, text: &str) -> Result<Delivery, String> {
        match self.injector.deliver_recovered(text).await {
            Ok(StopOutcome::Committed) => Ok(Delivery::Pasted),
            Ok(StopOutcome::Copied) => Ok(Delivery::Copied),
            Ok(StopOutcome::Nothing) => Err("nothing was inserted".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }
}

pub struct Session<F, C, I, E>
where
    F: SourceFactory,
    C: Connector,
    I: SessionInjector,
    E: SessionEffects,
{
    factory: F,
    connector: C,
    injector: I,
    effects: E,
    config: SessionConfig,
    phase: Phase,
    started: Option<Instant>,
    phase_started: Instant,
    last_error: Option<String>,
    last_transcript: Option<String>,
    last_outcome: Option<StopOutcome>,
    spool_path: Option<PathBuf>,
    source: Option<F::Source>,
    client: Option<C::Client>,
    spool: Option<Spool>,
    /// The provider drain runs in its own task so commands can be answered
    /// while a slow (local Whisper) final is draining. The task owns only the
    /// live session; the finish steps stay in `pump_finalising`.
    finalisation: Option<tokio::task::JoinHandle<Result<Vec<String>, SessionError>>>,
    /// Drained tail text handed from the drain task to the finish stage.
    finish_tail: Option<Vec<String>>,
    last_heartbeat: tokio::time::Instant,
    /// The uncommitted tail the server had shown; context for a reconnect.
    last_partial: Option<String>,
    reconnects: usize,
}

impl<F, C, I, E> Session<F, C, I, E>
where
    F: SourceFactory,
    C: Connector,
    C::Client: Send + 'static,
    I: SessionInjector,
    E: SessionEffects,
{
    pub fn new(factory: F, connector: C, injector: I, effects: E, config: SessionConfig) -> Self {
        Self {
            factory,
            connector,
            injector,
            effects,
            config,
            phase: Phase::Idle,
            started: None,
            phase_started: Instant::now(),
            last_error: None,
            last_transcript: None,
            last_outcome: None,
            spool_path: None,
            source: None,
            client: None,
            spool: None,
            finalisation: None,
            finish_tail: None,
            last_heartbeat: tokio::time::Instant::now(),
            last_partial: None,
            reconnects: 0,
        }
    }

    fn injector_mut(&mut self) -> &mut I {
        &mut self.injector
    }

    fn effects_mut(&mut self) -> &mut E {
        &mut self.effects
    }

    pub fn status(&self) -> Snapshot {
        Snapshot {
            phase: self.phase,
            elapsed: self
                .started
                .map(|start| start.elapsed())
                .unwrap_or_default(),
            phase_elapsed: self.phase_started.elapsed(),
            model: self.config.model.clone(),
            last_error: self.last_error.clone(),
            last_transcript: self.last_transcript.clone(),
            spool: self.spool_path.clone(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Apply saved settings to every seam for the next take. The controller
    /// calls this only while no take is active; live keyterms use
    /// [`Session::update_keyterms`] instead. The recordings directory and
    /// heartbeat are construction-time state and stay unchanged.
    pub fn apply_settings(&mut self, settings: &Settings) {
        self.config.apply_settings(settings);
        self.factory.apply_settings(settings);
        self.connector.apply_settings(settings);
        self.injector.apply_settings(settings);
        self.effects.apply_settings(settings);
    }

    /// Outcome of the last completed stop, for the door status contract.
    pub fn last_outcome(&self) -> Option<StopOutcome> {
        self.last_outcome
    }

    /// Retry the newest failed take through this session's connector/injector
    /// seams. Controller-only while idle; it never touches a live take.
    pub async fn retry_last(&mut self) -> RetryResult {
        let options = RetryOptions::in_dir(&self.config.recordings_dir);
        let mut backend = SessionRetry {
            connector: &mut self.connector,
            injector: &mut self.injector,
        };
        let result = crate::recovery::retry_last_with_backend(&options, &mut backend).await;
        // A successful or empty retry retires the failed take; do not leave its
        // path as stale `Snapshot.spool`. A quiet NoTake also clears a stale
        // path whose WAV is already gone (e.g. retried by another caller).
        if matches!(
            result.action,
            RetryAction::Pasted | RetryAction::Copied | RetryAction::NoSpeech
        ) || (result.action == RetryAction::NoTake
            && self.spool_path.as_ref().is_some_and(|path| !path.exists()))
        {
            self.spool_path = None;
        }
        result
    }

    /// Re-paste one history entry at most once through the session injector.
    /// Controller-only while idle: an active take keeps its focus token and
    /// partial state to itself and is refused rather than interrupted. The
    /// injector verifies the external target and either commits once through
    /// the focus-token addon or copies to the clipboard; see
    /// [`Router::paste_history`].
    pub async fn paste_history(&mut self, text: &str) -> Result<PasteHistoryResult, InjectError> {
        if matches!(
            self.phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        ) {
            return Err(InjectError::Paste(
                "a dictation is in progress; stop it before pasting a history entry".to_string(),
            ));
        }
        self.injector.paste_history(text).await
    }

    /// Replace the session-owned cue player (controller/test injection).
    pub fn set_tone_player(&mut self, player: TonePlayer) {
        self.config.cue_player = Some(player);
    }

    async fn play_cue(&self, cue: Cue) {
        if let Some(player) = &self.config.cue_player {
            player.play_quiet(cue).await;
        }
    }

    pub async fn start(&mut self, verb: DictationVerb) -> Result<(), SessionError> {
        // A start while a stop is still finalising is busy, not a failure: it
        // must not abort the finalising take or turn the phase into Error.
        if self.phase == Phase::Finalising {
            return Err(SessionError::Busy);
        }
        match self.start_inner(verb).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.fail(&error).await;
                Err(error)
            }
        }
    }

    async fn start_inner(&mut self, verb: DictationVerb) -> Result<(), SessionError> {
        match self.phase {
            Phase::Recording | Phase::Connecting => return Ok(()),
            Phase::Finalising => return Err(SessionError::Busy),
            Phase::Idle | Phase::Error => {}
        }
        self.reset_for_start();
        self.set_phase(Phase::Connecting);
        self.started = Some(Instant::now());
        let snapshot = self.status();
        self.effects_mut().panel(&snapshot).await;

        self.injector_mut().start(verb).await?;

        // Stop the media before capture begins, not after: a pause that lands
        // during the first chunks becomes a garbled first word.
        self.effects_mut().before_recording().await;
        let mut spool = Spool::create(&self.config.recordings_dir)?;
        self.spool_path = Some(spool.path().to_path_buf());
        let mut source = self.factory.open()?;
        self.effects_mut().listening().await;
        // Old start-cue point: the source is open and listening has begun,
        // before the provider connect (which may take a while).
        self.play_cue(Cue::Start).await;
        if self.config.mode == DictationMode::Batch {
            // Batch dictation has no live socket: the source chunks only go to
            // the spool, and the whole WAV is transcribed once after stop.
            self.spool = Some(spool);
            self.source = Some(source);
            self.set_phase(Phase::Recording);
            let snapshot = self.status();
            self.effects_mut().panel(&snapshot).await;
            self.last_heartbeat = tokio::time::Instant::now();
            return Ok(());
        }
        let mut pre_roll = connect_pre_roll(&self.config.model);

        let connector = &mut self.connector;
        let mut connect = Box::pin(connector.connect());
        let mut client = loop {
            tokio::select! {
                result = &mut connect => break result?,
                chunk = source.next_chunk() => {
                    let Some(chunk) = chunk? else {
                        return Err(SessionError::Audio(AudioError::Exited(
                            "the microphone ended while connecting".to_string(),
                        )));
                    };
                    spool.write(&chunk)?;
                    pre_roll.push(chunk);
                }
            }
        };
        drop(connect);

        loop {
            tokio::select! {
                event = client.next_event() => {
                    match event? {
                        Some(TranscriptEvent::SessionStarted { .. }) => break,
                        Some(_) => {}
                        None => return Err(SessionError::Closed),
                    }
                }
                chunk = source.next_chunk() => {
                    let Some(chunk) = chunk? else {
                        return Err(SessionError::Audio(AudioError::Exited(
                            "the microphone ended while connecting".to_string(),
                        )));
                    };
                    spool.write(&chunk)?;
                    pre_roll.push(chunk);
                }
            }
        }

        for chunk in pre_roll.into_chunks() {
            client.send_audio(&chunk).await?;
        }

        self.spool = Some(spool);
        self.source = Some(source);
        self.client = Some(client);
        self.set_phase(Phase::Recording);
        let snapshot = self.status();
        self.effects_mut().panel(&snapshot).await;
        self.last_heartbeat = tokio::time::Instant::now();
        Ok(())
    }

    /// One step of the recording loop. The controller calls this until it
    /// returns `Finished` or `stop` is requested.
    pub async fn pump(&mut self) -> Result<Pump, SessionError> {
        match self.pump_inner().await {
            Ok(pump) => Ok(pump),
            Err(error) => {
                self.fail(&error).await;
                Err(error)
            }
        }
    }

    async fn pump_inner(&mut self) -> Result<Pump, SessionError> {
        match self.phase {
            Phase::Recording => self.pump_recording().await,
            Phase::Finalising => self.pump_finalising().await,
            Phase::Idle | Phase::Error | Phase::Connecting => Ok(Pump::Finished),
        }
    }

    async fn pump_recording(&mut self) -> Result<Pump, SessionError> {
        if self.config.mode == DictationMode::Batch {
            return self.pump_batch_recording().await;
        }
        enum Step {
            Source(Result<Option<Vec<i16>>, AudioError>),
            Event(Result<Option<TranscriptEvent>, ProviderError>),
            Heartbeat,
        }

        let source = self.source.as_mut().ok_or(SessionError::NotStarted)?;
        let client = self.client.as_mut().ok_or(SessionError::NotStarted)?;
        let step = tokio::select! {
            result = source.next_chunk() => Step::Source(result),
            result = client.next_event() => Step::Event(result),
            _ = tokio::time::sleep_until(self.last_heartbeat + self.config.heartbeat) => Step::Heartbeat,
        };

        match step {
            Step::Source(Ok(Some(chunk))) => {
                self.spool
                    .as_mut()
                    .ok_or(SessionError::NotStarted)?
                    .write(&chunk)?;
                self.client
                    .as_mut()
                    .ok_or(SessionError::NotStarted)?
                    .send_audio(&chunk)
                    .await?;
                self.effects_mut().level(&chunk).await;
                Ok(Pump::Continue)
            }
            Step::Source(Ok(None)) => {
                // The source ended without a stop command. The controller
                // ends capture outside its select loop so the stop cue and
                // source close cannot be cancelled by an incoming command.
                Ok(Pump::SourceEnded)
            }
            Step::Source(Err(error)) => Err(SessionError::Audio(error)),
            Step::Event(Ok(Some(TranscriptEvent::Partial(text)))) => {
                // An empty partial is a keepalive, not a transcript.
                if text.is_empty() {
                    return Ok(Pump::Continue);
                }
                self.last_partial = Some(text.clone());
                self.effects_mut().partial(&text).await;
                self.injector_mut().partial(&text).await?;
                Ok(Pump::Continue)
            }
            Step::Event(Ok(Some(TranscriptEvent::Committed(text)))) => {
                self.last_partial = None;
                self.injector_mut().commit(&text).await?;
                self.append_transcript(&text);
                let snapshot = self.status();
                self.effects_mut().panel(&snapshot).await;
                Ok(Pump::Continue)
            }
            Step::Event(Ok(Some(TranscriptEvent::SessionStarted { .. }))) => Ok(Pump::Continue),
            Step::Event(Ok(None)) => {
                self.recover().await?;
                Ok(Pump::Continue)
            }
            Step::Event(Err(ProviderError::Transport(_))) => {
                self.recover().await?;
                Ok(Pump::Continue)
            }
            Step::Event(Err(error)) => Err(SessionError::Provider(error)),
            Step::Heartbeat => {
                self.effects_mut().heartbeat().await;
                self.last_heartbeat = tokio::time::Instant::now();
                Ok(Pump::Continue)
            }
        }
    }

    /// One step of a batch take's recording loop: capture to the spool and
    /// keep the overlay heartbeat alive; there is no provider socket to poll.
    async fn pump_batch_recording(&mut self) -> Result<Pump, SessionError> {
        enum Step {
            Source(Result<Option<Vec<i16>>, AudioError>),
            Heartbeat,
        }
        let source = self.source.as_mut().ok_or(SessionError::NotStarted)?;
        let step = tokio::select! {
            result = source.next_chunk() => Step::Source(result),
            _ = tokio::time::sleep_until(self.last_heartbeat + self.config.heartbeat) => Step::Heartbeat,
        };
        match step {
            Step::Source(Ok(Some(chunk))) => {
                self.spool
                    .as_mut()
                    .ok_or(SessionError::NotStarted)?
                    .write(&chunk)?;
                self.effects_mut().level(&chunk).await;
                Ok(Pump::Continue)
            }
            Step::Source(Ok(None)) => Ok(Pump::SourceEnded),
            Step::Source(Err(error)) => Err(SessionError::Audio(error)),
            Step::Heartbeat => {
                self.effects_mut().heartbeat().await;
                self.last_heartbeat = tokio::time::Instant::now();
                Ok(Pump::Continue)
            }
        }
    }

    async fn pump_finalising(&mut self) -> Result<Pump, SessionError> {
        if let Some(handle) = self.finalisation.as_mut() {
            let heartbeat = self.config.heartbeat.max(Duration::from_millis(1));
            let joined = loop {
                // The controller's select may drop this future between
                // iterations (media ticks, refused commands); use the
                // persisted timestamp so the overlay heartbeat is not reset
                // by every wakeup.
                let now = tokio::time::Instant::now();
                if now >= self.last_heartbeat + heartbeat {
                    self.effects.heartbeat().await;
                    self.last_heartbeat = tokio::time::Instant::now();
                }
                let wait = (self.last_heartbeat + heartbeat)
                    .saturating_duration_since(tokio::time::Instant::now());
                tokio::select! {
                    result = &mut *handle => break result,
                    _ = tokio::time::sleep(wait) => {}
                }
            };
            self.finalisation = None;
            let drained = joined.map_err(|error| SessionError::Finalisation(error.to_string()))?;
            self.finish_tail = Some(drained?);
            // The remaining finish steps (commit, injector stop, history and
            // spool settle) run on the next pump call, which the controller
            // runs outside its select loop so a command cannot cancel them.
            return Ok(Pump::Finishing);
        }
        let Some(tail) = self.finish_tail.take() else {
            return Err(SessionError::Finalisation(
                "the take has no running finalisation".to_string(),
            ));
        };
        for text in tail {
            self.injector.commit(&text).await?;
            self.append_transcript(&text);
        }
        let stop_outcome = self.injector.stop().await?;
        self.last_outcome = Some(stop_outcome);

        let has_text = self
            .last_transcript
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        if has_text {
            let text = self.last_transcript.clone().unwrap_or_default();
            let duration = self
                .started
                .map(|start| start.elapsed())
                .unwrap_or_default();
            self.effects.history(&text, duration).await;
            self.effects.done().await;
        } else {
            self.effects.no_speech().await;
        }
        // Successful and empty takes delete their WAV; the old keep_audio
        // setting is gone and no sidecar is written for a successful take. A
        // failed take (see `fail`) keeps the spool for retry-last.
        let outcome = if has_text {
            TakeOutcome::Success
        } else {
            TakeOutcome::Empty
        };
        if let Some(spool) = self.spool.take() {
            let _ = spool.settle(outcome)?;
        } else if let Some(path) = self.spool_path.clone() {
            let _ = settle_path(&path, outcome)?;
        }
        self.spool_path = None;
        self.set_phase(Phase::Idle);
        self.started = None;
        let snapshot = self.status();
        self.effects_mut().panel(&snapshot).await;
        Ok(Pump::Finished)
    }

    /// End capture and start background finalisation. Returns as soon as the
    /// source is closed and the finalisation task is running; the phase is
    /// already `Finalising`, so the controller can publish it and refuse new
    /// starts while the task drains, commits and records history.
    pub async fn stop_capture(&mut self) -> Result<(), SessionError> {
        match self.phase {
            Phase::Idle | Phase::Error | Phase::Finalising => Ok(()),
            Phase::Connecting => {
                let error = SessionError::NotStarted;
                self.fail(&error).await;
                Err(error)
            }
            Phase::Recording => {
                if let Err(error) = self.begin_finalisation().await {
                    self.fail(&error).await;
                    return Err(error);
                }
                Ok(())
            }
        }
    }

    async fn begin_finalisation(&mut self) -> Result<(), SessionError> {
        if self.phase == Phase::Finalising {
            return Ok(());
        }
        if self.phase != Phase::Recording {
            return Err(SessionError::NotStarted);
        }
        self.set_phase(Phase::Finalising);
        self.last_heartbeat = tokio::time::Instant::now();
        let snapshot = self.status();
        self.effects_mut().panel(&snapshot).await;
        self.effects_mut().transcribing().await;
        // Stop-cue point: entering Finalising, before the source closes and
        // the drain/flush begins, exactly like the synchronous path.
        self.play_cue(Cue::Stop).await;

        if let Some(source) = self.source.as_mut() {
            source.stop().await;
        }
        self.source = None;

        let drain_timeout = self.config.drain_timeout;
        self.finish_tail = None;
        if self.config.mode == DictationMode::Batch {
            // Finalise the WAV header, read the finished recording and run the
            // whole-file transcription in the background finalisation task so
            // controller commands keep being answered while it runs.
            let spool = self.spool.as_mut().ok_or(SessionError::NotStarted)?;
            spool.finalise_header()?;
            let path = spool.path().to_path_buf();
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "take.wav".to_string());
            let wav = std::fs::read(&path)
                .map_err(|error| SessionError::Audio(AudioError::Io(error.to_string())))?;
            let task = self.connector.batch_task(file_name, wav);
            self.finalisation = Some(tokio::spawn(async move {
                match task.await {
                    Ok(transcript) => {
                        let text = transcript.text.trim().to_string();
                        Ok(if text.is_empty() {
                            Vec::new()
                        } else {
                            vec![text]
                        })
                    }
                    Err(error) => Err(SessionError::Batch(error)),
                }
            }));
            return Ok(());
        }
        if let Some(mut client) = self.client.take() {
            self.finalisation = Some(tokio::spawn(async move {
                match tokio::time::timeout(drain_timeout, client.stop_and_drain()).await {
                    Ok(result) => result.map_err(SessionError::Provider),
                    Err(_) => Err(SessionError::DrainTimeout(drain_timeout)),
                }
            }));
        } else {
            // A stop during an interrupted reconnect has no live client left;
            // there is no drain, only the local finish steps.
            self.finish_tail = Some(Vec::new());
        }
        Ok(())
    }

    /// Blocking compatibility stop for direct callers and the quit path: end
    /// capture, then wait until the background finalisation has delivered its
    /// result. Controller commands use [`Session::stop_capture`] so new input
    /// can be refused while the phase is `Finalising`.
    pub async fn stop(&mut self) -> Result<Snapshot, SessionError> {
        self.stop_capture().await?;
        while self.phase == Phase::Finalising {
            self.pump().await?;
        }
        Ok(self.status())
    }

    pub async fn cancel(&mut self) {
        // A cancel discards the audio of a take that is still being captured.
        // A failed take (Error) or an aborted connecting take (Idle with a
        // spool path) keeps its finalised WAV for retry-last: cancelling after
        // the failure must not delete that recovery copy.
        // Let an in-flight finalisation finish first: its drain task still
        // holds the live client and the spool is its responsibility.
        while self.phase == Phase::Finalising {
            if self.pump().await.is_err() {
                break;
            }
        }
        let discard_audio = matches!(
            self.phase,
            Phase::Connecting | Phase::Recording | Phase::Finalising
        );
        if let Some(source) = self.source.as_mut() {
            source.stop().await;
        }
        if let Some(client) = self.client.as_mut() {
            client.close().await;
        }
        self.source = None;
        self.client = None;
        self.injector.cancel().await;
        if discard_audio {
            if let Some(spool) = self.spool.take() {
                let path = spool.path().to_path_buf();
                if let Err(error) = spool.settle(TakeOutcome::Empty) {
                    tracing::warn!("could not delete a cancelled recording: {error}");
                    // The audio survived cleanup: keep it visible as the
                    // failed-take retry candidate instead of hiding it.
                    self.spool_path = Some(path);
                } else {
                    self.spool_path = None;
                }
            } else if let Some(path) = self.spool_path.clone() {
                if let Err(error) = settle_path(&path, TakeOutcome::Empty) {
                    tracing::warn!("could not delete a cancelled recording: {error}");
                    self.spool_path = Some(path);
                } else {
                    self.spool_path = None;
                }
            }
        }
        self.last_outcome = None;
        self.set_phase(Phase::Idle);
        self.started = None;
        let snapshot = self.status();
        self.effects.panel(&snapshot).await;
    }

    /// Cancel an in-flight local transcription immediately. The local
    /// inference worker cannot be interrupted inside whisper.cpp, so its
    /// background task is aborted and any eventual text is discarded instead
    /// of being committed, copied or written to history. The take's private
    /// WAV is removed, pending injection is dropped without copying, and the
    /// session returns to Idle so the overlay disappears at once.
    pub async fn cancel_transcription(&mut self) {
        if self.phase != Phase::Finalising {
            return;
        }
        if let Some(handle) = self.finalisation.take() {
            handle.abort();
        }
        self.finish_tail = None;
        if let Some(source) = self.source.as_mut() {
            source.stop().await;
        }
        if let Some(client) = self.client.as_mut() {
            client.close().await;
        }
        self.source = None;
        self.client = None;
        self.injector.cancel().await;
        if let Some(spool) = self.spool.take() {
            let path = spool.path().to_path_buf();
            if let Err(error) = spool.settle(TakeOutcome::Empty) {
                tracing::warn!("could not delete a cancelled transcription's recording: {error}");
                self.spool_path = Some(path);
            } else {
                self.spool_path = None;
            }
        } else if let Some(path) = self.spool_path.clone() {
            if let Err(error) = settle_path(&path, TakeOutcome::Empty) {
                tracing::warn!("could not delete a cancelled transcription's recording: {error}");
                self.spool_path = Some(path);
            } else {
                self.spool_path = None;
            }
        }
        self.last_transcript = None;
        self.last_partial = None;
        self.last_outcome = None;
        self.started = None;
        self.reconnects = 0;
        self.set_phase(Phase::Idle);
        let snapshot = self.status();
        self.effects.panel(&snapshot).await;
    }

    /// Cancel a take that is still capturing or connecting, without
    /// finalising it. The microphone and live client are closed immediately,
    /// pending injection is dropped without copying, the private WAV is
    /// removed, and the session returns to Idle so overlay mode shows its
    /// standby microphone again. This is the dictation-card X in overlay mode.
    pub async fn cancel_dictation(&mut self) {
        if !matches!(self.phase, Phase::Connecting | Phase::Recording) {
            return;
        }
        self.finish_tail = None;
        if let Some(source) = self.source.as_mut() {
            source.stop().await;
        }
        if let Some(client) = self.client.as_mut() {
            client.close().await;
        }
        self.source = None;
        self.client = None;
        self.injector.cancel().await;
        if let Some(spool) = self.spool.take() {
            let path = spool.path().to_path_buf();
            if let Err(error) = spool.settle(TakeOutcome::Empty) {
                tracing::warn!("could not delete a cancelled dictation's recording: {error}");
                self.spool_path = Some(path);
            } else {
                self.spool_path = None;
            }
        } else if let Some(path) = self.spool_path.clone() {
            if let Err(error) = settle_path(&path, TakeOutcome::Empty) {
                tracing::warn!("could not delete a cancelled dictation's recording: {error}");
                self.spool_path = Some(path);
            } else {
                self.spool_path = None;
            }
        }
        self.last_error = None;
        self.last_transcript = None;
        self.last_partial = None;
        self.last_outcome = None;
        self.started = None;
        self.reconnects = 0;
        self.set_phase(Phase::Idle);
        let snapshot = self.status();
        self.effects.panel(&snapshot).await;
    }

    /// A `keyterms` edit while a take is running: the server replaces the
    /// list it holds, so the next segment is biased with the new vocabulary
    /// and no restart interrupts the dictation. With no live socket there is
    /// nothing to tell; the saved settings apply to the next take.
    pub async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), SessionError> {
        self.connector.set_keyterms(keyterms);
        let Some(client) = self.client.as_mut() else {
            return Ok(());
        };
        client
            .update_keyterms(keyterms)
            .await
            .map_err(SessionError::Provider)
    }

    /// Called by the controller when a `start` future was cancelled while it
    /// was still connecting. The local source and spool were dropped by the
    /// cancelled future; the WAV stays on disk for `retry-last`.
    pub async fn abort_connecting(&mut self) {
        if self.phase != Phase::Connecting {
            return;
        }
        let _ = self.injector.abort().await;
        self.last_outcome = None;
        self.set_phase(Phase::Idle);
        self.started = None;
        let snapshot = self.status();
        self.effects.panel(&snapshot).await;
    }

    /// Re-open the socket after it dropped, without losing the take.
    ///
    /// The microphone keeps running: its chunks are spooled and buffered (up
    /// to two seconds) and replayed once the new session is live, so speech
    /// from the gap still reaches the transcript. The new session gets the
    /// tail of what was already said as `previous_text`, which keeps the
    /// sentence in context. A second drop is allowed once more; after that
    /// the take fails and the spool stays for `retry-last`.
    async fn recover(&mut self) -> Result<(), SessionError> {
        if self.reconnects >= MAX_RECONNECTS {
            return Err(SessionError::Closed);
        }
        self.reconnects += 1;
        if let Some(client) = self.client.as_mut() {
            client.close().await;
        }
        self.client = None;

        let context = self.context_tail();
        let deadline = tokio::time::Instant::now() + RECONNECT_TIMEOUT;
        let mut gap = PreRoll::new();

        let mut client = {
            let connector = &mut self.connector;
            let mut connect = Box::pin(connector.reconnect(context));
            let spool = self.spool.as_mut().ok_or(SessionError::NotStarted)?;
            let source = self.source.as_mut().ok_or(SessionError::NotStarted)?;
            loop {
                tokio::select! {
                    result = &mut connect => break result?,
                    chunk = source.next_chunk() => {
                        let Some(chunk) = chunk? else {
                            return Err(SessionError::Audio(AudioError::Exited(
                                "the microphone ended while reconnecting".to_string(),
                            )));
                        };
                        spool.write(&chunk)?;
                        gap.push(chunk);
                    }
                    _ = tokio::time::sleep_until(deadline) => return Err(SessionError::Closed),
                }
            }
        };

        // Audio may only be sent after the new session announces itself.
        {
            let spool = self.spool.as_mut().ok_or(SessionError::NotStarted)?;
            let source = self.source.as_mut().ok_or(SessionError::NotStarted)?;
            loop {
                tokio::select! {
                    event = client.next_event() => match event? {
                        Some(TranscriptEvent::SessionStarted { .. }) => break,
                        Some(_) => {}
                        None => return Err(SessionError::Closed),
                    },
                    chunk = source.next_chunk() => {
                        let Some(chunk) = chunk? else {
                            return Err(SessionError::Audio(AudioError::Exited(
                                "the microphone ended while reconnecting".to_string(),
                            )));
                        };
                        spool.write(&chunk)?;
                        gap.push(chunk);
                    }
                    _ = tokio::time::sleep_until(deadline) => return Err(SessionError::Closed),
                }
            }
        }

        for chunk in gap.into_chunks() {
            client.send_audio(&chunk).await?;
        }
        self.client = Some(client);
        Ok(())
    }

    /// The last 50 characters the server had shown, committed text plus the
    /// uncommitted partial, for `previous_text`.
    fn context_tail(&self) -> Option<String> {
        if !self.config.reconnect_context {
            return None;
        }
        crate::provider::context_tail(
            self.last_transcript.as_deref(),
            self.last_partial.as_deref(),
        )
    }

    async fn fail(&mut self, error: &SessionError) {
        self.set_phase(Phase::Error);
        self.last_error = Some(error.to_string());
        self.last_outcome = None;
        if let Some(source) = self.source.as_mut() {
            source.stop().await;
        }
        if let Some(client) = self.client.as_mut() {
            client.close().await;
        }
        self.source = None;
        self.client = None;
        let _ = self.injector.abort().await;
        self.play_cue(Cue::Error).await;
        if let Some(spool) = self.spool.take() {
            // Keep the WAV for retry-last: finalise the header, never delete.
            let _ = spool.settle(TakeOutcome::Failure);
        }
        self.effects.error(&error.to_string()).await;
        let snapshot = self.status();
        self.effects.panel(&snapshot).await;
    }

    fn append_transcript(&mut self, text: &str) {
        append_transcript_text(&mut self.last_transcript, text);
    }

    fn reset_for_start(&mut self) {
        self.last_error = None;
        self.last_transcript = None;
        self.last_outcome = None;
        self.last_partial = None;
        self.reconnects = 0;
        self.spool_path = None;
        self.source = None;
        self.client = None;
        self.spool = None;
    }

    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.phase_started = Instant::now();
    }
}

fn append_transcript_text(last_transcript: &mut Option<String>, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    match last_transcript {
        Some(existing) => {
            existing.push(' ');
            existing.push_str(text);
        }
        None => *last_transcript = Some(text.to_string()),
    }
}
