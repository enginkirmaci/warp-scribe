//! The transcription-provider seam and its Scribe implementation.
//!
//! Warp Scribe has exactly one provider, ElevenLabs Scribe, but the session,
//! controller, CLI and UI never touch its wire format: they speak
//! [`TranscriptionProvider`], [`LiveSession`], [`LiveOptions`],
//! [`TranscriptEvent`], [`BatchOptions`] and the mapped error types from this
//! module. The Scribe URL/query construction, WebSocket frames, JSON message
//! types and multipart form live under [`scribe`], below this seam.
//!
//! The live path is Scribe Realtime with the old URL options, model fallback,
//! commit strategies, keyterms, secondary languages, v3-only option rules,
//! reconnect context and bounded drain. File retry and `transcribe --file` use
//! the Scribe batch endpoint with its model fallback; key verification is a
//! free realtime `session_started` handshake with no audio uploaded.
//!
//! No error or log from this module contains the API key or a transcript.

pub mod scribe;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thiserror::Error;

use crate::key::ApiKey;
use crate::paths::Paths;
use crate::settings::{Engine, Settings};

pub use crate::audio::{WavAudio, WavError, WavFile, parse_wav, read_wav};
pub use scribe::{
    BATCH_FALLBACK_MODEL, BATCH_MODEL, BATCH_TIMEOUT, BATCH_URL, CONNECT_TIMEOUT, DRAIN_QUIET,
    DRAIN_TIMEOUT, FALLBACK_MODEL, REALTIME_URL, ScribeLiveSession, ScribeProvider, VERIFY_TIMEOUT,
    url_for,
};

/// The boxed future returned by the object-safe provider methods.
pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The reconnect context limit the Scribe docs recommend for `previous_text`.
pub const RECONNECT_CONTEXT_CHARS: usize = 50;

/// Provider-neutral live session options.
///
/// `language: None` means "let Scribe detect"; Warp Scribe never rewrites it
/// from the old desktop language file.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveOptions {
    pub engine: Engine,
    pub fallback_to_local: bool,
    pub model: String,
    pub language: Option<String>,
    pub secondary_languages: Vec<String>,
    pub commit: String,
    pub vad_silence_threshold_secs: f64,
    pub keyterms: Vec<String>,
    pub filter_background_audio: bool,
    pub multilang_mode: bool,
    pub keepalive_interval_ms: u64,
}

impl Default for LiveOptions {
    fn default() -> Self {
        Self {
            engine: Engine::ElevenLabs,
            fallback_to_local: false,
            model: "scribe_v3_live".to_string(),
            language: None,
            secondary_languages: Vec::new(),
            commit: "vad".to_string(),
            vad_silence_threshold_secs: 1.0,
            keyterms: Vec::new(),
            filter_background_audio: false,
            multilang_mode: false,
            keepalive_interval_ms: 0,
        }
    }
}

impl LiveOptions {
    /// Translate the settings document into provider-neutral live options.
    /// `language = auto` becomes `None`, so the wire request omits it.
    pub fn from_settings(settings: &Settings) -> Self {
        let language = engine_language(settings.active_language());
        Self {
            engine: settings.engine,
            fallback_to_local: settings.fallback_to_local,
            // The Scribe live model id stays the configured cloud model; the
            // local engine identifies itself as `whisper-medium` through
            // `LiveSession::model()` and status/history, never as a Scribe
            // wire model. Cloud key verification while the engine is local
            // must still start with the configured Scribe model.
            model: settings.model.clone(),
            language,
            secondary_languages: settings.secondary_languages.clone(),
            commit: settings.commit.clone(),
            vad_silence_threshold_secs: settings.vad_silence_threshold_secs,
            keyterms: settings.keyterms.clone(),
            filter_background_audio: settings.filter_background_audio,
            multilang_mode: settings.multilang_mode,
            keepalive_interval_ms: settings.keepalive_interval_ms,
        }
    }
}

/// A normalized realtime event above the seam. Wire variants (`final`,
/// `committed_with_timestamps`, unknown messages) are folded by the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptEvent {
    SessionStarted { session_id: String },
    Partial(String),
    Committed(String),
}

/// The server's mapped failure, carrying a stable code for diagnostics and a
/// user-facing sentence that never contains a transcript or key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    pub code: String,
    pub sentence: String,
}

impl ServerError {
    pub fn new(code: impl Into<String>) -> Self {
        let code = code.into();
        let sentence = server_sentence(&code).to_string();
        Self { code, sentence }
    }
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.sentence)
    }
}

/// The user sentence for a Scribe server error code.
pub fn server_sentence(code: &str) -> &'static str {
    scribe::protocol::user_sentence(code)
}

/// A realtime failure mapped to a user-facing sentence. No variant includes
/// the API key or a transcript.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProviderError {
    #[error("cannot build the realtime URL: {0}")]
    Url(String),
    #[error("cannot reach ElevenLabs: {0}")]
    Connect(String),
    #[error("ElevenLabs rejected the connection ({status}): {message}")]
    Handshake { status: u16, message: String },
    #[error("{0}")]
    Server(ServerError),
    #[error("the realtime connection failed: {0}")]
    Transport(String),
    #[error("the realtime message was not understood: {0}")]
    Protocol(String),
    /// A local-engine failure (model unavailable, load or inference error).
    #[error("{0}")]
    Local(String),
}

impl ProviderError {
    /// True when the handshake was refused because the requested model is not
    /// available to this account; the client retries once with the fallback.
    pub fn is_model_rejection(&self) -> bool {
        match self {
            Self::Handshake { status, message } => {
                *status == 404
                    || *status == 422
                    || (*status == 400 && message.to_ascii_lowercase().contains("model"))
            }
            _ => false,
        }
    }
}

/// A batch transcription failure mapped to a user-facing sentence.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BatchError {
    #[error("the ElevenLabs batch request timed out; check your network connection and try again")]
    Timeout,
    #[error("cannot reach ElevenLabs: {0}; check your network connection and try again")]
    Connect(String),
    #[error("ElevenLabs rejected the API key (401). Check it with `warp-scribe-cli config check`.")]
    Unauthorized,
    #[error("the ElevenLabs quota is exhausted (402). Check the plan or billing.")]
    QuotaExceeded,
    #[error("ElevenLabs is rate limiting (429). Wait a few seconds and try again.")]
    RateLimited,
    #[error("ElevenLabs had a server error (HTTP {status}). Try again shortly.")]
    ServerError { status: u16 },
    #[error("ElevenLabs rejected the request (HTTP {status}).")]
    Rejected { status: u16 },
    #[error(
        "ElevenLabs refused the model `{model}` (HTTP {status}) and `{fallback}` was refused too."
    )]
    ModelRefused {
        status: u16,
        model: String,
        fallback: String,
    },
    #[error("ElevenLabs returned an unexpected batch response")]
    BadResponse,
    /// A local-engine batch failure (model unavailable, load, WAV or inference).
    #[error("{0}")]
    Local(String),
}

/// Optional fields beyond the audio, file name and model for a batch request.
///
/// `keyterms` is repeated as one multipart field per term, which is how the
/// API's own SDKs encode a list. `numbers_format` is `digits` or `words` and
/// only Scribe v3 honours it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatchOptions {
    pub language: Option<String>,
    pub keyterms: Vec<String>,
    pub no_verbatim: bool,
    pub numbers_format: Option<&'static str>,
    /// Tag non-speech audio events such as `[laughter]` in the transcript.
    pub tag_audio_events: bool,
    /// Which engine handles this batch request.
    pub engine: Engine,
    /// Only retries set this: when the engine is ElevenLabs and a verified
    /// local model is ready, use it instead of the cloud batch endpoint.
    pub local_fallback: bool,
}

impl BatchOptions {
    /// The options the old retry and file paths sent: resolved language (auto
    /// omitted), keyterms, `no_verbatim` and digits.
    pub fn from_settings(settings: &Settings) -> Self {
        let language = engine_language(settings.active_language());
        Self {
            language,
            keyterms: settings.keyterms.clone(),
            no_verbatim: settings.batch_no_verbatim,
            numbers_format: Some(settings.batch_numbers_format.as_str()),
            tag_audio_events: settings.batch_tag_audio_events,
            engine: settings.engine,
            local_fallback: false,
        }
    }

    /// Batch options derived only from live options: the batch benefits are
    /// enabled by default (`no_verbatim`, digits, no audio-event tags). Used by
    /// connectors constructed without a settings document.
    pub fn from_live_options(options: &LiveOptions) -> Self {
        Self {
            language: options.language.clone(),
            keyterms: options.keyterms.clone(),
            no_verbatim: true,
            numbers_format: Some("digits"),
            tag_audio_events: false,
            engine: options.engine,
            // Normal dictation never falls back to the local engine; only
            // retry-last/retry of a failed take may, and that path sets the
            // flag from its own options.
            local_fallback: false,
        }
    }

    /// The batch options for a failed-take retry: same as
    /// [`BatchOptions::from_settings`] plus the configured local retry
    /// fallback flag.
    pub fn for_retry(settings: &Settings) -> Self {
        Self {
            local_fallback: settings.fallback_to_local,
            ..Self::from_settings(settings)
        }
    }
}

/// Resolve one engine's language setting into the provider-neutral option:
/// `auto` becomes `None` (the engine detects), a fixed code is sent as-is.
pub(crate) fn engine_language(raw: &str) -> Option<String> {
    if raw.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(raw.to_string())
    }
}

/// One batch transcription result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTranscript {
    pub text: String,
    pub model: String,
}

/// The realtime file-transcription pacing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pace {
    /// Send 100 ms chunks at real-time pace.
    #[default]
    Realtime,
    /// Send as fast as possible (tests and very short files).
    None,
}

/// The committed segments from one realtime file transcription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeTranscript {
    pub segments: Vec<String>,
    pub model: String,
}

/// Join committed segments in order for the plain/JSON transcript text.
pub fn join_segments(segments: &[String]) -> String {
    segments.join(" ")
}

/// A successful realtime key-verification handshake: no audio was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedKey {
    /// The model that accepted the session (the fallback if it was used).
    pub model: String,
    pub session_id: Option<String>,
}

/// The result of the free realtime key check. It never contains the key or
/// any transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    Valid { model: String },
    Refused { reason: String },
}

impl KeyCheck {
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Valid { .. } => None,
            Self::Refused { reason } => Some(reason),
        }
    }

    /// The single line `verify-key` prints: `valid` or the reason.
    pub fn line(&self) -> String {
        match self {
            Self::Valid { .. } => "valid".to_string(),
            Self::Refused { reason } => reason.clone(),
        }
    }
}

impl std::fmt::Display for KeyCheck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.line())
    }
}

/// The last 50 characters the server has shown (committed plus an uncommitted
/// partial), for `previous_text` on a reconnect. `None` when there is nothing
/// worth sending.
pub fn context_tail(committed: Option<&str>, partial: Option<&str>) -> Option<String> {
    let mut text = committed.unwrap_or_default().to_string();
    if let Some(partial) = partial
        && !partial.trim().is_empty()
    {
        text.push(' ');
        text.push_str(partial);
    }
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let tail: String = text
        .chars()
        .rev()
        .take(RECONNECT_CONTEXT_CHARS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let tail = tail.trim().to_string();
    (!tail.is_empty()).then_some(tail)
}

/// One live transcription session above the seam: audio in, normalized events
/// out, keyterms updates, bounded stop/drain and close.
pub trait LiveSession: Send {
    fn send_audio<'a>(
        &'a mut self,
        samples: &'a [i16],
    ) -> ProviderFuture<'a, Result<(), ProviderError>>;
    fn commit<'a>(&'a mut self) -> ProviderFuture<'a, Result<(), ProviderError>>;
    fn update_keyterms<'a>(
        &'a mut self,
        keyterms: &'a [String],
    ) -> ProviderFuture<'a, Result<(), ProviderError>>;
    fn next_event<'a>(
        &'a mut self,
    ) -> ProviderFuture<'a, Result<Option<TranscriptEvent>, ProviderError>>;
    /// Commit and wait (bounded) for the final segment(s).
    fn stop_and_drain<'a>(&'a mut self) -> ProviderFuture<'a, Result<Vec<String>, ProviderError>>;
    fn close<'a>(&'a mut self) -> ProviderFuture<'a, ()>;
    /// The model this session actually connected with (the fallback when one
    /// was needed).
    fn model(&self) -> &str;
}

/// The provider seam: open a live session (with optional reconnect context),
/// transcribe a WAV through the batch path and verify the key with the free
/// realtime handshake.
pub trait TranscriptionProvider: Send + Sync {
    fn connect_live<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
        previous_text: Option<String>,
    ) -> ProviderFuture<'a, Result<Box<dyn LiveSession>, ProviderError>>;

    fn transcribe_batch<'a>(
        &'a self,
        file_name: &'a str,
        wav: &'a [u8],
        key: Option<&'a ApiKey>,
        options: &'a BatchOptions,
    ) -> ProviderFuture<'a, Result<BatchTranscript, BatchError>>;

    /// Verify an ElevenLabs key. Local engine sessions never call this.
    fn verify_key<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
    ) -> ProviderFuture<'a, Result<VerifiedKey, ProviderError>>;

    /// Configure the local Whisper language used when a retry falls back to
    /// the local engine. Providers without a local engine ignore it.
    fn set_whisper_language(&self, _language: Option<String>) {}

    /// Configure the local Whisper model, threads, beam, encoder window and
    /// device for the next take. Providers without a local engine ignore it.
    fn set_whisper_config(&self, _config: crate::whisper::WhisperConfig) {}
}

/// The production Scribe provider (key verification and cloud-only callers).
/// Tests point its endpoint URLs at local WebSocket/HTTP servers.
pub fn provider() -> ScribeProvider {
    ScribeProvider::new()
}

/// The engine-selecting provider used by live dictation, batch transcription
/// and retries: it dispatches to ElevenLabs Scribe or the in-process Whisper
/// Medium engine from [`LiveOptions::engine`] / [`BatchOptions::engine`], and
/// applies the retry-only local fallback. `models_dir` is Warp Scribe's
/// private model folder.
pub fn engine_provider(paths: &Paths) -> EngineProvider {
    EngineProvider::new(paths.models_dir.clone())
}

/// The production realtime drain constants, re-exported for callers that tune
/// timeouts in tests.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = CONNECT_TIMEOUT;
pub const DEFAULT_DRAIN_TIMEOUT: Duration = DRAIN_TIMEOUT;
pub const DEFAULT_BATCH_TIMEOUT: Duration = BATCH_TIMEOUT;

/// The engine-selecting provider: it dispatches live and batch work to
/// ElevenLabs Scribe or the in-process Whisper Medium engine based on the
/// options, and applies the retry-only local fallback for cloud takes. The
/// Scribe provider is still the only key-verification path.
#[derive(Debug, Clone)]
pub struct EngineProvider {
    scribe: ScribeProvider,
    whisper: crate::whisper::WhisperProvider,
    /// The local engine's own language setting, used when a cloud retry
    /// falls back to Whisper. Kept separate from the cloud language.
    whisper_language: Arc<Mutex<Option<String>>>,
}

impl EngineProvider {
    /// Production engines: real Scribe endpoints and the pinned local model
    /// under `models_dir`.
    pub fn new(models_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            scribe: ScribeProvider::new(),
            whisper: crate::whisper::WhisperProvider::new(models_dir),
            whisper_language: Arc::new(Mutex::new(None)),
        }
    }

    /// Explicit providers (tests inject local HTTP endpoints and scripted
    /// local engines).
    pub fn with_providers(
        scribe: ScribeProvider,
        whisper: crate::whisper::WhisperProvider,
    ) -> Self {
        Self {
            scribe,
            whisper,
            whisper_language: Arc::new(Mutex::new(None)),
        }
    }

    pub fn whisper(&self) -> &crate::whisper::WhisperProvider {
        &self.whisper
    }

    /// Set the Whisper language used for direct local requests and for the
    /// retry-only local fallback.
    pub fn set_whisper_language(&self, language: Option<String>) {
        *self
            .whisper_language
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = language;
    }

    /// Apply the local engine's next-take config.
    pub fn set_local_config(&self, config: crate::whisper::WhisperConfig) {
        self.whisper.set_config(config);
    }

    fn local_options(&self, options: &BatchOptions) -> Option<BatchOptions> {
        let language = self
            .whisper_language
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        let mut local = options.clone();
        local.language = engine_language(&language);
        Some(local)
    }
}

impl TranscriptionProvider for EngineProvider {
    fn connect_live<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
        previous_text: Option<String>,
    ) -> ProviderFuture<'a, Result<Box<dyn LiveSession>, ProviderError>> {
        match options.engine {
            Engine::Whisper => self.whisper.connect_live(options, None, previous_text),
            Engine::ElevenLabs => self.scribe.connect_live(options, key, previous_text),
        }
    }

    fn transcribe_batch<'a>(
        &'a self,
        file_name: &'a str,
        wav: &'a [u8],
        key: Option<&'a ApiKey>,
        options: &'a BatchOptions,
    ) -> ProviderFuture<'a, Result<BatchTranscript, BatchError>> {
        let local = options.engine == Engine::Whisper
            || (options.local_fallback && self.whisper.model_ready());
        if local {
            let local_options = self
                .local_options(options)
                .unwrap_or_else(|| options.clone());
            return self.whisper.transcribe_batch_owned(
                file_name.to_string(),
                wav.to_vec(),
                local_options,
            );
        }
        TranscriptionProvider::transcribe_batch(&self.scribe, file_name, wav, key, options)
    }

    fn verify_key<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
    ) -> ProviderFuture<'a, Result<VerifiedKey, ProviderError>> {
        TranscriptionProvider::verify_key(&self.scribe, options, key)
    }

    fn set_whisper_language(&self, language: Option<String>) {
        EngineProvider::set_whisper_language(self, language);
    }

    fn set_whisper_config(&self, config: crate::whisper::WhisperConfig) {
        EngineProvider::set_local_config(self, config);
    }
}
