//! The ElevenLabs Scribe implementation of the provider seam.
//!
//! Everything Scribe-specific — the realtime URL and query rules, the
//! WebSocket protocol, the batch multipart request, the model fallbacks and
//! the free realtime key handshake — lives under this module. Callers above
//! the seam see only the provider-neutral types in [`crate::provider`].
//! Ported from omarchy-scribe's `realtime/` and `transcribe.rs` (MIT; see
//! NOTICE).

mod batch;
pub(crate) mod protocol;
mod realtime;

use std::time::Duration;

use crate::audio::{CHUNK_DURATION, CHUNK_SAMPLES, WavAudio};
use crate::key::ApiKey;
use crate::provider::{
    BatchError, BatchOptions, BatchTranscript, KeyCheck, LiveOptions, LiveSession, Pace,
    ProviderError, ProviderFuture, RealtimeTranscript, TranscriptEvent, TranscriptionProvider,
    VerifiedKey,
};

pub use batch::{BATCH_FALLBACK_MODEL, BATCH_MODEL, BATCH_TIMEOUT, BATCH_URL};
pub(crate) use realtime::install_crypto_provider;
pub use realtime::{
    CONNECT_TIMEOUT, DRAIN_QUIET, DRAIN_TIMEOUT, FALLBACK_MODEL, REALTIME_URL, ScribeLiveSession,
    url_for,
};

/// The bounded wait for the free key-verification handshake.
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(15);

/// The production Scribe provider, with test overrides for the two endpoint
/// bases and the timeouts.
#[derive(Debug, Clone)]
pub struct ScribeProvider {
    realtime_url: String,
    batch_url: String,
    connect_timeout: Duration,
    drain_timeout: Duration,
    drain_quiet: Duration,
    batch_timeout: Duration,
    verify_timeout: Duration,
}

impl Default for ScribeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl ScribeProvider {
    /// The production provider: ElevenLabs realtime and batch endpoints with
    /// the old timeouts.
    pub fn new() -> Self {
        Self {
            realtime_url: REALTIME_URL.to_string(),
            batch_url: BATCH_URL.to_string(),
            connect_timeout: CONNECT_TIMEOUT,
            drain_timeout: DRAIN_TIMEOUT,
            drain_quiet: DRAIN_QUIET,
            batch_timeout: BATCH_TIMEOUT,
            verify_timeout: VERIFY_TIMEOUT,
        }
    }

    /// A provider pointed at local test servers.
    pub fn with_endpoints(realtime_url: impl Into<String>, batch_url: impl Into<String>) -> Self {
        Self::new()
            .with_realtime_url(realtime_url)
            .with_batch_url(batch_url)
    }

    pub fn with_realtime_url(mut self, realtime_url: impl Into<String>) -> Self {
        self.realtime_url = realtime_url.into();
        self
    }

    pub fn with_batch_url(mut self, batch_url: impl Into<String>) -> Self {
        self.batch_url = batch_url.into();
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn with_drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    pub fn with_drain_quiet(mut self, quiet: Duration) -> Self {
        self.drain_quiet = quiet;
        self
    }

    pub fn with_batch_timeout(mut self, timeout: Duration) -> Self {
        self.batch_timeout = timeout;
        self
    }

    pub fn with_verify_timeout(mut self, timeout: Duration) -> Self {
        self.verify_timeout = timeout;
        self
    }

    /// Open a live session with no reconnect context.
    pub async fn connect(
        &self,
        options: &LiveOptions,
        key: &ApiKey,
    ) -> Result<ScribeLiveSession, ProviderError> {
        self.connect_with_context(options, key, None).await
    }

    /// Open a live session. `previous_text` rides on the first audio chunk of
    /// the new session (reconnect context); the primary model falls back once
    /// to Scribe v2 Realtime if the handshake rejects it.
    pub async fn connect_with_context(
        &self,
        options: &LiveOptions,
        key: &ApiKey,
        previous_text: Option<String>,
    ) -> Result<ScribeLiveSession, ProviderError> {
        realtime::connect_with_context(
            &self.realtime_url,
            options,
            key,
            previous_text,
            self.connect_timeout,
            self.drain_timeout,
            self.drain_quiet,
        )
        .await
    }

    /// Batch-transcribe WAV bytes. Scribe v3 first, Scribe v2 on a model
    /// refusal; the accepted flags mirror the old app.
    pub async fn transcribe_batch(
        &self,
        file_name: &str,
        wav: &[u8],
        key: &ApiKey,
        options: &BatchOptions,
    ) -> Result<BatchTranscript, BatchError> {
        batch::transcribe_batch(
            &self.batch_url,
            self.batch_timeout,
            file_name,
            wav,
            key,
            options,
        )
        .await
    }

    /// Stream a WAV through the live endpoint at real-time pace (or as fast
    /// as possible), reporting partial/committed events and returning the
    /// committed segments.
    pub async fn transcribe_realtime_file(
        &self,
        audio: &WavAudio,
        options: &LiveOptions,
        key: &ApiKey,
        pace: Pace,
        on_event: &mut dyn FnMut(TranscriptEvent),
    ) -> Result<RealtimeTranscript, ProviderError> {
        let mut session = self.connect_with_context(options, key, None).await?;
        let mut segments: Vec<String> = Vec::new();

        for (index, chunk) in audio.samples.chunks(CHUNK_SAMPLES).enumerate() {
            if index > 0 && pace == Pace::Realtime {
                wait_until(
                    &mut session,
                    tokio::time::Instant::now() + CHUNK_DURATION,
                    &mut segments,
                    on_event,
                )
                .await?;
            } else {
                drain_ready(&mut session, &mut segments, on_event).await?;
            }
            session.send_audio(chunk).await?;
        }

        let tail = session.stop_and_drain().await?;
        for text in tail {
            on_event(TranscriptEvent::Committed(text.clone()));
            push_segment(&mut segments, text);
        }

        Ok(RealtimeTranscript {
            segments,
            model: session.model().to_string(),
        })
    }

    /// Prove the key with a free realtime handshake: connect, wait for
    /// `session_started` and close without sending any audio. Detailed failure
    /// variants let `doctor` map auth/model/account errors.
    pub async fn verify_key(
        &self,
        options: &LiveOptions,
        key: &ApiKey,
    ) -> Result<VerifiedKey, ProviderError> {
        let mut session = self.connect_with_context(options, key, None).await?;
        let model = session.model().to_string();
        let attempt = async {
            loop {
                match session.next_event().await? {
                    Some(TranscriptEvent::SessionStarted { session_id }) => {
                        return Ok(session_id);
                    }
                    Some(_) => continue,
                    None => {
                        return Err(ProviderError::Connect(
                            "ElevenLabs closed the connection before `session_started`".to_string(),
                        ));
                    }
                }
            }
        };
        let result = tokio::time::timeout(self.verify_timeout, attempt).await;
        session.close().await;
        match result {
            Err(_) => Err(ProviderError::Connect(format!(
                "ElevenLabs did not start a session within {} s",
                self.verify_timeout.as_secs()
            ))),
            Ok(Ok(session_id)) => Ok(VerifiedKey {
                model,
                session_id: (!session_id.is_empty()).then_some(session_id),
            }),
            Ok(Err(error)) => Err(error),
        }
    }

    /// The convenience `verify-key` result: `valid` or the mapped reason, with
    /// no key or transcript inside.
    pub async fn check_key(&self, options: &LiveOptions, key: &ApiKey) -> KeyCheck {
        match self.verify_key(options, key).await {
            Ok(verified) => KeyCheck::Valid {
                model: verified.model,
            },
            Err(error) => KeyCheck::Refused {
                reason: error.to_string(),
            },
        }
    }
}

async fn wait_until(
    session: &mut ScribeLiveSession,
    deadline: tokio::time::Instant,
    segments: &mut Vec<String>,
    on_event: &mut dyn FnMut(TranscriptEvent),
) -> Result<(), ProviderError> {
    loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return Ok(()),
            event = session.next_event() => match event? {
                Some(event) => handle_event(event, segments, on_event),
                None => return Err(closed_early()),
            },
        }
    }
}

async fn drain_ready(
    session: &mut ScribeLiveSession,
    segments: &mut Vec<String>,
    on_event: &mut dyn FnMut(TranscriptEvent),
) -> Result<(), ProviderError> {
    loop {
        tokio::select! {
            biased;
            event = session.next_event() => match event? {
                Some(event) => handle_event(event, segments, on_event),
                None => return Err(closed_early()),
            },
            _ = tokio::time::sleep(Duration::ZERO) => return Ok(()),
        }
    }
}

fn handle_event(
    event: TranscriptEvent,
    segments: &mut Vec<String>,
    on_event: &mut dyn FnMut(TranscriptEvent),
) {
    match event {
        TranscriptEvent::Partial(text) => on_event(TranscriptEvent::Partial(text)),
        TranscriptEvent::Committed(text) => {
            on_event(TranscriptEvent::Committed(text.clone()));
            push_segment(segments, text);
        }
        TranscriptEvent::SessionStarted { .. } => {}
    }
}

fn push_segment(segments: &mut Vec<String>, text: String) {
    let text = text.trim().to_string();
    if !text.is_empty() {
        segments.push(text);
    }
}

fn closed_early() -> ProviderError {
    ProviderError::Transport("the connection closed before the audio finished".to_string())
}

/// The missing-key sentence shared by every cloud entry point. Local engine
/// paths never pass through this check.
pub const MISSING_KEY: &str = "no ElevenLabs API key; run `warp-scribe-cli config check`";

impl TranscriptionProvider for ScribeProvider {
    fn connect_live<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
        previous_text: Option<String>,
    ) -> ProviderFuture<'a, Result<Box<dyn LiveSession>, ProviderError>> {
        Box::pin(async move {
            let Some(key) = key else {
                return Err(ProviderError::Connect(MISSING_KEY.to_string()));
            };
            let session = self
                .connect_with_context(options, key, previous_text)
                .await?;
            Ok(Box::new(session) as Box<dyn LiveSession>)
        })
    }

    fn transcribe_batch<'a>(
        &'a self,
        file_name: &'a str,
        wav: &'a [u8],
        key: Option<&'a ApiKey>,
        options: &'a BatchOptions,
    ) -> ProviderFuture<'a, Result<BatchTranscript, BatchError>> {
        Box::pin(async move {
            let Some(key) = key else {
                return Err(BatchError::Connect(MISSING_KEY.to_string()));
            };
            ScribeProvider::transcribe_batch(self, file_name, wav, key, options).await
        })
    }

    fn verify_key<'a>(
        &'a self,
        options: &'a LiveOptions,
        key: Option<&'a ApiKey>,
    ) -> ProviderFuture<'a, Result<VerifiedKey, ProviderError>> {
        Box::pin(async move {
            let Some(key) = key else {
                return Err(ProviderError::Connect(MISSING_KEY.to_string()));
            };
            ScribeProvider::verify_key(self, options, key).await
        })
    }
}

/// Remove a key from text that came from an external endpoint. Defense in
/// depth: errors must never carry the key even if a server echoes it.
pub(crate) fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_string();
    }
    text.replace(secret, "<redacted>")
}

/// Truncate to a byte limit on a character boundary, adding an ellipsis.
pub(crate) fn truncate(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let mut end = limit;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}
