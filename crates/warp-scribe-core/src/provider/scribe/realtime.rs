//! The Scribe Realtime WebSocket transport, below the provider seam.
//!
//! One socket, one normalized event stream, bounded drain on stop. The URL,
//! header, JSON and message-type details stay in this module. All errors are
//! redacted against the key: an endpoint that echoes the key in a handshake
//! body or error code still cannot put it in a log or report. Ported from
//! omarchy-scribe's `realtime/mod.rs` (MIT; see NOTICE).

use std::sync::Once;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use url::Url;

use crate::audio::SAMPLE_RATE;
use crate::key::ApiKey;
use crate::provider::scribe::protocol::{self, ProtocolError, ServerEvent};
use crate::provider::scribe::{redact_secret, truncate};
use crate::provider::{
    LiveOptions, LiveSession, ProviderError, ProviderFuture, ServerError, TranscriptEvent,
};

pub const REALTIME_URL: &str = "wss://api.elevenlabs.io/v1/speech-to-text/realtime";
pub const FALLBACK_MODEL: &str = "scribe_v2_realtime";
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
pub const DRAIN_QUIET: Duration = Duration::from_millis(200);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

static INSTALL_CRYPTO: Once = Once::new();

#[allow(deprecated)] // ring's provider lacks post-quantum support; it is the small, packagable choice.
/// Install ring as the rustls provider for every TLS client in the process.
pub(crate) fn install_crypto_provider() {
    INSTALL_CRYPTO.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Serialize)]
struct AudioMessage {
    message_type: &'static str,
    audio_base_64: String,
    commit: bool,
    sample_rate: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_text: Option<String>,
}

#[derive(Serialize)]
struct KeytermsMessage<'a> {
    message_type: &'static str,
    keyterms: &'a [String],
}

/// A live Scribe Realtime session.
pub struct ScribeLiveSession {
    stream: Socket,
    closed: bool,
    /// Sent with the first chunk of the connection, then forgotten.
    previous_text: Option<String>,
    model: String,
    drain_timeout: Duration,
    drain_quiet: Duration,
    /// Kept only to redact echoed server text; never printed.
    api_key: ApiKey,
}

impl std::fmt::Debug for ScribeLiveSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScribeLiveSession")
            .field("model", &self.model)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl ScribeLiveSession {
    pub fn model(&self) -> &str {
        &self.model
    }

    pub async fn send_audio(&mut self, samples: &[i16]) -> Result<(), ProviderError> {
        self.send_audio_with_commit(samples, false).await
    }

    async fn send_audio_with_commit(
        &mut self,
        samples: &[i16],
        commit: bool,
    ) -> Result<(), ProviderError> {
        if samples.is_empty() && !commit {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let message = AudioMessage {
            message_type: "input_audio_chunk",
            audio_base_64: STANDARD.encode(bytes),
            commit,
            sample_rate: SAMPLE_RATE,
            previous_text: self.previous_text.clone(),
        };
        self.send_text(serde_json::to_string(&message).map_err(|error| {
            ProviderError::Transport(format!("cannot encode the audio chunk: {error}"))
        })?)
        .await?;
        // Only the first chunk of a connection may carry the context.
        self.previous_text = None;
        Ok(())
    }

    /// Replace the session's keyterm list without reconnecting. An empty list
    /// clears it, which also stops the keyterm surcharge.
    pub async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), ProviderError> {
        let message = KeytermsMessage {
            message_type: "update_keyterms",
            keyterms,
        };
        self.send_text(serde_json::to_string(&message).map_err(|error| {
            ProviderError::Transport(format!("cannot encode the keyterms: {error}"))
        })?)
        .await
    }

    /// Send the explicit commit the server acts on: an empty audio chunk with
    /// `commit: true`. A standalone `{"message_type":"commit"}` was not enough
    /// for a segment that ends on speech in the old client.
    pub async fn commit(&mut self) -> Result<(), ProviderError> {
        self.send_audio_with_commit(&[], true).await
    }

    /// The next normalized event, or `None` when the socket closed.
    pub async fn next_event(&mut self) -> Result<Option<TranscriptEvent>, ProviderError> {
        if self.closed {
            return Ok(None);
        }
        loop {
            match self.stream.next().await {
                None => {
                    self.closed = true;
                    return Ok(None);
                }
                Some(Err(tungstenite::Error::ConnectionClosed))
                | Some(Err(tungstenite::Error::AlreadyClosed)) => {
                    self.closed = true;
                    return Ok(None);
                }
                Some(Err(error)) => return Err(map_transport(error, &self.api_key)),
                Some(Ok(Message::Text(text))) => {
                    let event = protocol::parse_server_message(text.as_str()).map_err(
                        |error: ProtocolError| ProviderError::Protocol(error.to_string()),
                    )?;
                    match event {
                        ServerEvent::SessionStarted { session_id } => {
                            return Ok(Some(TranscriptEvent::SessionStarted { session_id }));
                        }
                        ServerEvent::Partial(text) => {
                            return Ok(Some(TranscriptEvent::Partial(text)));
                        }
                        ServerEvent::Final(text)
                        | ServerEvent::Committed(text)
                        | ServerEvent::CommittedWithTimestamps(text) => {
                            return Ok(Some(TranscriptEvent::Committed(text)));
                        }
                        ServerEvent::Error(code) => {
                            let code = truncate(redact_secret(&code, self.api_key.expose()), 100);
                            return Err(ProviderError::Server(ServerError::new(code)));
                        }
                        ServerEvent::Ignored => continue,
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    self.closed = true;
                    return Ok(None);
                }
                Some(Ok(_)) => continue,
            }
        }
    }

    /// Ask the server to commit, then wait (bounded) for the final segment(s).
    /// Returns the committed text received during the drain.
    pub async fn stop_and_drain(&mut self) -> Result<Vec<String>, ProviderError> {
        self.commit().await?;
        let deadline = tokio::time::Instant::now() + self.drain_timeout;
        let mut committed = Vec::new();
        let mut quiet_until = None;
        loop {
            let until = quiet_until.unwrap_or(deadline);
            match tokio::time::timeout_at(until, self.next_event()).await {
                Err(_) => break,
                Ok(Ok(Some(TranscriptEvent::Committed(text)))) => {
                    committed.push(text);
                    quiet_until = Some(tokio::time::Instant::now() + self.drain_quiet);
                }
                Ok(Ok(Some(_))) => continue,
                Ok(Ok(None)) => break,
                Ok(Err(error)) => {
                    self.close().await;
                    return Err(error);
                }
            }
        }
        self.close().await;
        Ok(committed)
    }

    pub async fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.stream.close(None).await;
    }

    async fn send_text(&mut self, text: String) -> Result<(), ProviderError> {
        if self.closed {
            return Err(ProviderError::Transport("connection is closed".to_string()));
        }
        self.stream
            .send(Message::Text(text.into()))
            .await
            .map_err(|error| map_transport(error, &self.api_key))
    }
}

impl LiveSession for ScribeLiveSession {
    fn send_audio<'a>(
        &'a mut self,
        samples: &'a [i16],
    ) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move { ScribeLiveSession::send_audio(self, samples).await })
    }

    fn commit<'a>(&'a mut self) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move { ScribeLiveSession::commit(self).await })
    }

    fn update_keyterms<'a>(
        &'a mut self,
        keyterms: &'a [String],
    ) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move { ScribeLiveSession::update_keyterms(self, keyterms).await })
    }

    fn next_event<'a>(
        &'a mut self,
    ) -> ProviderFuture<'a, Result<Option<TranscriptEvent>, ProviderError>> {
        Box::pin(async move { ScribeLiveSession::next_event(self).await })
    }

    fn stop_and_drain<'a>(&'a mut self) -> ProviderFuture<'a, Result<Vec<String>, ProviderError>> {
        Box::pin(async move { ScribeLiveSession::stop_and_drain(self).await })
    }

    fn close<'a>(&'a mut self) -> ProviderFuture<'a, ()> {
        Box::pin(async move { ScribeLiveSession::close(self).await })
    }

    fn model(&self) -> &str {
        &self.model
    }
}

/// Build the Scribe Realtime URL with the old option rules.
///
/// The model fallback only gets what it supports: turn prediction is
/// downgraded to `vad`, and filter/multilang/keepalive are omitted for any
/// model that is not Scribe v3 Live. `language: None` (the new `auto`) omits
/// `language_code` entirely.
pub fn url_for(base: &str, options: &LiveOptions, model: &str) -> Result<Url, ProviderError> {
    let mut url = Url::parse(base).map_err(|error| ProviderError::Url(error.to_string()))?;
    url.set_query(None);
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("model_id", model)
            .append_pair("audio_format", "pcm_16000")
            .append_pair("commit_strategy", effective_commit(model, &options.commit))
            .append_pair(
                "vad_silence_threshold_secs",
                &options.vad_silence_threshold_secs.to_string(),
            )
            .append_pair("include_timestamps", "false");
        if let Some(language) = &options.language {
            query.append_pair("language_code", language);
        }
        for language in &options.secondary_languages {
            query.append_pair("secondary_languages", language);
        }
        for term in &options.keyterms {
            query.append_pair("keyterms", term);
        }
        if is_v3_live(model) {
            if options.filter_background_audio {
                query.append_pair("filter_background_audio", "true");
            }
            if options.multilang_mode {
                query.append_pair("multilang_mode", "true");
            }
            if options.keepalive_interval_ms > 0 {
                query.append_pair(
                    "keepalive_interval_ms",
                    &options.keepalive_interval_ms.to_string(),
                );
            }
        }
    }
    Ok(url)
}

/// Scribe v3 Live is the only model that accepts turn prediction,
/// multilingual mode, background filtering and keepalive.
fn is_v3_live(model: &str) -> bool {
    model.starts_with("scribe_v3_live")
}

/// A strategy the model cannot run is downgraded rather than sent and refused.
fn effective_commit<'a>(model: &str, commit: &'a str) -> &'a str {
    if commit == "turn_prediction" && !is_v3_live(model) {
        "vad"
    } else {
        commit
    }
}

/// Connect with optional reconnect context, retrying once with the fallback
/// model when the primary model is refused by the handshake.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn connect_with_context(
    base: &str,
    options: &LiveOptions,
    key: &ApiKey,
    previous_text: Option<String>,
    connect_timeout: Duration,
    drain_timeout: Duration,
    drain_quiet: Duration,
) -> Result<ScribeLiveSession, ProviderError> {
    let primary = url_for(base, options, &options.model)?;
    match connect_once(
        primary,
        key,
        previous_text.clone(),
        options.model.clone(),
        connect_timeout,
        drain_timeout,
        drain_quiet,
    )
    .await
    {
        Ok(session) => Ok(session),
        Err(error) if error.is_model_rejection() && options.model != FALLBACK_MODEL => {
            let fallback = url_for(base, options, FALLBACK_MODEL)?;
            connect_once(
                fallback,
                key,
                previous_text,
                FALLBACK_MODEL.to_string(),
                connect_timeout,
                drain_timeout,
                drain_quiet,
            )
            .await
            .map_err(|fallback_error| {
                ProviderError::Connect(format!(
                    "{error}; retry with {FALLBACK_MODEL} failed: {fallback_error}"
                ))
            })
        }
        Err(error) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_once(
    url: Url,
    key: &ApiKey,
    previous_text: Option<String>,
    model: String,
    connect_timeout: Duration,
    drain_timeout: Duration,
    drain_quiet: Duration,
) -> Result<ScribeLiveSession, ProviderError> {
    install_crypto_provider();
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|error| map_transport(error, key))?;
    let key_header = HeaderValue::from_str(key.expose())
        .map_err(|_| ProviderError::Connect("the API key has invalid characters".to_string()))?;
    let user_agent =
        HeaderValue::from_str(&format!("warp-scribe/{}", env!("CARGO_PKG_VERSION")))
            .map_err(|_| ProviderError::Connect("cannot build the User-Agent".to_string()))?;
    request.headers_mut().insert("xi-api-key", key_header);
    request.headers_mut().insert("user-agent", user_agent);

    let (stream, _response) = tokio::time::timeout(connect_timeout, connect_async(request))
        .await
        .map_err(|_| {
            ProviderError::Connect(format!(
                "the connection timed out after {} ms",
                connect_timeout.as_millis()
            ))
        })?
        .map_err(|error| map_transport(error, key))?;
    Ok(ScribeLiveSession {
        stream,
        closed: false,
        previous_text,
        model,
        drain_timeout,
        drain_quiet,
        api_key: key.clone(),
    })
}

fn map_transport(error: tungstenite::Error, key: &ApiKey) -> ProviderError {
    match error {
        tungstenite::Error::Http(response) => {
            let status = response.status().as_u16();
            let raw = response
                .body()
                .as_ref()
                .map(|body| String::from_utf8_lossy(body).trim().to_string())
                .filter(|body| !body.is_empty())
                .unwrap_or_else(|| response.status().to_string());
            // A rejection body is untrusted remote text. Remove every control
            // character and collapse runs before it can reach a log line or a
            // toast body. The allowlisted model-rejection phrase remains plain
            // printable text, and a reflected key is still redacted below.
            let printable: String = raw
                .chars()
                .map(|character| {
                    if character.is_control() {
                        ' '
                    } else {
                        character
                    }
                })
                .collect();
            let one_line = printable.split_whitespace().collect::<Vec<_>>().join(" ");
            let message = truncate(redact_secret(&one_line, key.expose()), 200);
            ProviderError::Handshake { status, message }
        }
        tungstenite::Error::Io(error) => {
            ProviderError::Connect(redact_secret(&error.to_string(), key.expose()))
        }
        tungstenite::Error::Url(error) => ProviderError::Url(error.to_string()),
        other => ProviderError::Transport(redact_secret(&other.to_string(), key.expose())),
    }
}
