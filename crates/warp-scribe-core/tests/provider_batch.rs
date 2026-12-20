//! T13: the Scribe batch endpoint, WAV parsing/validation and realtime file
//! transcription against local HTTP and WebSocket servers. No live API or key.
//!
//! Ported from omarchy-scribe's `tests/transcribe.rs` (MIT; see NOTICE).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use warp_scribe_core::audio::{CHUNK_SAMPLES, SAMPLE_RATE};
use warp_scribe_core::key::ApiKey;
use warp_scribe_core::provider::{
    BATCH_FALLBACK_MODEL, BATCH_MODEL, BatchError, BatchOptions, BatchTranscript, LiveOptions,
    Pace, ProviderError, ScribeProvider, TranscriptEvent, WavAudio, WavError, join_segments,
    parse_wav, read_wav,
};
use warp_scribe_core::settings::{BatchNumbersFormat, Settings};

const KEY: &str = "test-key";

fn key() -> ApiKey {
    ApiKey::new(KEY).unwrap()
}

// ---------------------------------------------------------------------------
// WAV fixtures and parser tests
// ---------------------------------------------------------------------------

fn pcm(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

fn push_chunk(out: &mut Vec<u8>, id: &str, payload: &[u8]) {
    out.extend_from_slice(&id.as_bytes()[..4]);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

fn wav_bytes(
    encoding: u16,
    channels: u16,
    sample_rate: u32,
    bits: u16,
    data: &[u8],
    before_fmt: &[(&str, Vec<u8>)],
    after_fmt: &[(&str, Vec<u8>)],
) -> Vec<u8> {
    let block_align = channels * bits / 8;
    let byte_rate = sample_rate * u32::from(block_align);
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&encoding.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&sample_rate.to_le_bytes());
    fmt.extend_from_slice(&byte_rate.to_le_bytes());
    fmt.extend_from_slice(&block_align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());

    let mut chunks = Vec::new();
    for (id, payload) in before_fmt {
        push_chunk(&mut chunks, id, payload);
    }
    push_chunk(&mut chunks, "fmt ", &fmt);
    for (id, payload) in after_fmt {
        push_chunk(&mut chunks, id, payload);
    }
    push_chunk(&mut chunks, "data", data);

    let mut out = Vec::with_capacity(12 + chunks.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((chunks.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(&chunks);
    out
}

fn mono_wav(samples: &[i16]) -> Vec<u8> {
    wav_bytes(1, 1, SAMPLE_RATE, 16, &pcm(samples), &[], &[])
}

fn audio(samples: Vec<i16>) -> WavAudio {
    WavAudio {
        sample_rate: SAMPLE_RATE,
        samples,
    }
}

#[test]
fn parses_16khz_mono_pcm_and_tolerates_extra_chunks() {
    let bytes = wav_bytes(
        1,
        1,
        16_000,
        16,
        &pcm(&[1, -2, 300, 400]),
        &[("JUNK", vec![0xaa; 7])],
        &[("LIST", b"INFOISFT\x05\x00\x00\x00test\0".to_vec())],
    );
    let audio = parse_wav(&bytes).unwrap();
    assert_eq!(audio.sample_rate, 16_000);
    assert_eq!(audio.samples, vec![1, -2, 300, 400]);
    assert!((audio.duration_s() - 0.000_25).abs() < 1e-12);
}

#[test]
fn rejects_stereo_8_bit_float_and_wrong_rates() {
    let stereo = wav_bytes(1, 2, 16_000, 16, &pcm(&[1, 2, 3, 4]), &[], &[]);
    assert!(matches!(
        parse_wav(&stereo),
        Err(WavError::UnsupportedChannels { channels: 2 })
    ));
    assert!(
        WavError::UnsupportedChannels { channels: 2 }
            .to_string()
            .contains("mono")
    );

    let eight_bit = wav_bytes(1, 1, 16_000, 8, &[0, 1, 2], &[], &[]);
    assert!(matches!(
        parse_wav(&eight_bit),
        Err(WavError::UnsupportedBits { bits: 8 })
    ));

    let float = wav_bytes(3, 1, 16_000, 32, &[0; 8], &[], &[]);
    let error = parse_wav(&float).unwrap_err();
    assert!(matches!(
        error,
        WavError::UnsupportedEncoding { encoding: 3 }
    ));
    assert!(error.to_string().contains("PCM"));

    let wrong_rate = wav_bytes(1, 1, 44_100, 16, &pcm(&[0; 4]), &[], &[]);
    assert!(matches!(
        parse_wav(&wrong_rate),
        Err(WavError::UnsupportedSampleRate { rate: 44_100 })
    ));
}

#[test]
fn rejects_non_wav_and_truncated_files() {
    assert_eq!(parse_wav(b"not a wave file"), Err(WavError::NotWav));

    let bytes = mono_wav(&[1, 2, 3, 4]);
    // Drop three bytes of the payload so the last 16-bit sample is incomplete.
    let truncated = &bytes[..bytes.len() - 3];
    assert!(matches!(parse_wav(truncated), Err(WavError::Truncated)));
}

#[test]
fn read_wav_keeps_the_original_bytes_and_reports_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("take.wav");
    let bytes = mono_wav(&[1, -2, 300]);
    std::fs::write(&path, &bytes).unwrap();
    let wav = read_wav(&path).unwrap();
    assert_eq!(wav.bytes, bytes);
    assert_eq!(wav.audio.samples, vec![1, -2, 300]);

    let missing = read_wav(&dir.path().join("missing.wav")).unwrap_err();
    assert!(matches!(missing, WavError::Read { .. }));
    assert!(missing.to_string().contains("missing.wav"));
}

// ---------------------------------------------------------------------------
// A raw HTTP server for the batch client
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl CapturedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

struct HttpServer {
    base: String,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    handle: JoinHandle<()>,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn read_request(stream: &mut TcpStream) -> CapturedRequest {
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "connection closed before the request headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position;
        }
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap().to_string();
    let path = parts.next().unwrap().to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < length {
        let mut chunk = [0u8; 8192];
        let read = stream.read(&mut chunk).await.unwrap();
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(length);

    CapturedRequest {
        method,
        path,
        headers,
        body,
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        404 => "Not Found",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        _ => "Internal Server Error",
    }
}

async fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let response = format!(
        "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        reason(status),
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    let _ = stream.shutdown().await;
}

/// Serve one scripted response per request, recording every request.
async fn serve(responses: Vec<(u16, &'static str)>) -> HttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/v1/speech-to-text",
        listener.local_addr().unwrap()
    );
    let captured = Arc::new(Mutex::new(Vec::new()));
    let server_captured = captured.clone();
    let handle = tokio::spawn(async move {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            server_captured.lock().unwrap().push(request);
            respond(&mut stream, status, body).await;
        }
    });
    HttpServer {
        base,
        captured,
        handle,
    }
}

fn multipart_fields(body: &[u8], name: &str) -> Vec<String> {
    let text = String::from_utf8_lossy(body).into_owned();
    let marker = format!("name=\"{name}\"");
    let mut values = Vec::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find(&marker) {
        let after = &rest[start + marker.len()..];
        let Some(value_start) = after.find("\r\n\r\n") else {
            break;
        };
        let tail = &after[value_start + 4..];
        let end = tail.find("\r\n--").unwrap_or(tail.len());
        values.push(tail[..end].trim_end_matches(['\r', '\n']).to_string());
        rest = &tail[end..];
    }
    values
}

fn multipart_field(body: &[u8], name: &str) -> Option<String> {
    multipart_fields(body, name).into_iter().next()
}

fn batch_provider(base: &str, timeout: Duration) -> ScribeProvider {
    ScribeProvider::new()
        .with_batch_url(base.to_string())
        .with_batch_timeout(timeout)
}

async fn batch_call(
    base: &str,
    wav: &[u8],
    language: Option<&str>,
    timeout: Duration,
) -> Result<BatchTranscript, BatchError> {
    let options = BatchOptions {
        language: language.map(str::to_string),
        ..BatchOptions::default()
    };
    batch_provider(base, timeout)
        .transcribe_batch("sample.wav", wav, &key(), &options)
        .await
}

async fn batch_error(status: u16, body: &'static str) -> BatchError {
    // The second response is bait: a client that incorrectly retries would
    // succeed and make `unwrap_err` panic below.
    let server = serve(vec![(status, body), (200, r#"{"text":"retried"}"#)]).await;
    let wav = mono_wav(&[1, -2, 300, 400]);
    let result = batch_call(&server.base, &wav, None, Duration::from_secs(5)).await;
    server.handle.abort();
    result.unwrap_err()
}

// ---------------------------------------------------------------------------
// Batch tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn transcribe_batch_posts_the_expected_multipart_and_reads_the_text() {
    let server = serve(vec![(
        200,
        r#"{"text":"merhaba dünya","language_code":"tr"}"#,
    )])
    .await;
    let wav = mono_wav(&[1, -2, 300, 400]);
    let transcript = batch_call(&server.base, &wav, Some("tr"), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(transcript.text, "merhaba dünya");
    assert_eq!(transcript.model, BATCH_MODEL);

    server.handle.await.unwrap();
    let requests = server.captured.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/speech-to-text");
    assert_eq!(request.header("xi-api-key"), Some(KEY));
    assert!(
        request
            .header("user-agent")
            .unwrap()
            .starts_with("warp-scribe/"),
        "{:?}",
        request.header("user-agent")
    );
    assert!(
        request
            .header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );

    assert_eq!(
        multipart_field(&request.body, "model_id").as_deref(),
        Some(BATCH_MODEL)
    );
    assert_eq!(
        multipart_field(&request.body, "tag_audio_events").as_deref(),
        Some("false")
    );
    assert_eq!(
        multipart_field(&request.body, "language_code").as_deref(),
        Some("tr")
    );
    let text = String::from_utf8_lossy(&request.body);
    assert!(text.contains("name=\"file\""));
    assert!(text.contains("filename=\"sample.wav\""));
    assert!(text.contains("Content-Type: audio/wav"));
    assert!(
        find(&request.body, &wav).is_some(),
        "the multipart body must carry the original WAV bytes"
    );
}

#[tokio::test]
async fn batch_options_from_settings_send_no_verbatim_digits_and_keyterms() {
    let server = serve(vec![(200, r#"{"text":"ok"}"#)]).await;
    let wav = mono_wav(&[1, -2]);
    let settings = Settings {
        language: "tr".to_string(),
        keyterms: vec!["Warp".to_string(), "Scribe".to_string()],
        ..Settings::default()
    };
    let options = BatchOptions::from_settings(&settings);
    assert!(options.no_verbatim);
    assert_eq!(options.numbers_format, Some("digits"));
    assert!(!options.tag_audio_events);
    assert_eq!(options.language.as_deref(), Some("tr"));
    assert_eq!(options.keyterms, vec!["Warp", "Scribe"]);

    let transcript = batch_provider(&server.base, Duration::from_secs(5))
        .transcribe_batch("take.wav", &wav, &key(), &options)
        .await
        .unwrap();
    assert_eq!(transcript.text, "ok");
    server.handle.await.unwrap();
    let requests = server.captured.lock().unwrap();
    let body = &requests[0].body;
    assert_eq!(
        multipart_field(body, "no_verbatim").as_deref(),
        Some("true")
    );
    assert_eq!(
        multipart_field(body, "numbers_format").as_deref(),
        Some("digits")
    );
    assert_eq!(
        multipart_field(body, "tag_audio_events").as_deref(),
        Some("false")
    );
    assert_eq!(
        multipart_field(body, "language_code").as_deref(),
        Some("tr")
    );
    assert_eq!(
        multipart_fields(body, "keyterms"),
        vec!["Warp".to_string(), "Scribe".to_string()]
    );

    let auto = BatchOptions::from_settings(&Settings::default());
    assert_eq!(auto.language, None);
    assert!(auto.no_verbatim);
    assert_eq!(auto.numbers_format, Some("digits"));
    assert!(!auto.tag_audio_events);
}

#[tokio::test]
async fn batch_controls_drive_no_verbatim_numbers_format_and_audio_tags() {
    let server = serve(vec![(200, r#"{"text":"bir iki"}"#)]).await;
    let wav = mono_wav(&[1, -2, 3]);
    let settings = Settings {
        batch_no_verbatim: false,
        batch_numbers_format: BatchNumbersFormat::Words,
        batch_tag_audio_events: true,
        ..Settings::default()
    };
    let options = BatchOptions::from_settings(&settings);
    assert!(!options.no_verbatim);
    assert_eq!(options.numbers_format, Some("words"));
    assert!(options.tag_audio_events);

    batch_provider(&server.base, Duration::from_secs(5))
        .transcribe_batch("take.wav", &wav, &key(), &options)
        .await
        .unwrap();
    server.handle.await.unwrap();
    let requests = server.captured.lock().unwrap();
    let body = &requests[0].body;
    assert_eq!(multipart_field(body, "no_verbatim"), None);
    assert_eq!(
        multipart_field(body, "numbers_format").as_deref(),
        Some("words")
    );
    assert_eq!(
        multipart_field(body, "tag_audio_events").as_deref(),
        Some("true")
    );
}

#[tokio::test]
async fn no_verbatim_cleans_hesitations_the_model_left_in_the_transcript() {
    let wav = mono_wav(&[1, -2]);
    let text = "Şimdi o paneli, eee, paneli kontrol edelim.";

    let server = serve(vec![(
        200,
        r#"{"text":"Şimdi o paneli, eee, paneli kontrol edelim."}"#,
    )])
    .await;
    let options = BatchOptions::from_settings(&Settings::default());
    assert!(options.no_verbatim);
    let transcript = batch_provider(&server.base, Duration::from_secs(5))
        .transcribe_batch("take.wav", &wav, &key(), &options)
        .await
        .unwrap();
    assert_eq!(transcript.text, "Şimdi o paneli, paneli kontrol edelim.");
    server.handle.await.unwrap();

    let server = serve(vec![(
        200,
        r#"{"text":"Şimdi o paneli, eee, paneli kontrol edelim."}"#,
    )])
    .await;
    let options = BatchOptions {
        no_verbatim: false,
        ..BatchOptions::from_settings(&Settings::default())
    };
    let transcript = batch_provider(&server.base, Duration::from_secs(5))
        .transcribe_batch("take.wav", &wav, &key(), &options)
        .await
        .unwrap();
    assert_eq!(transcript.text, text);
    server.handle.await.unwrap();
}

#[tokio::test]
async fn transcribe_batch_omits_the_language_field_for_auto() {
    let server = serve(vec![(200, r#"{"text":"hello"}"#)]).await;
    let wav = mono_wav(&[0, 1, 2, 3]);
    batch_call(&server.base, &wav, None, Duration::from_secs(5))
        .await
        .unwrap();
    server.handle.await.unwrap();
    let requests = server.captured.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(multipart_field(&requests[0].body, "language_code"), None);
}

#[tokio::test]
async fn transcribe_batch_maps_auth_quota_rate_and_server_errors_without_retrying() {
    assert_eq!(
        batch_error(401, r#"{"detail":"invalid api key"}"#).await,
        BatchError::Unauthorized
    );
    assert_eq!(
        batch_error(402, r#"{"detail":"quota exceeded"}"#).await,
        BatchError::QuotaExceeded
    );
    assert_eq!(
        batch_error(429, r#"{"detail":"rate limited"}"#).await,
        BatchError::RateLimited
    );
    assert_eq!(
        batch_error(500, r#"{"detail":"boom"}"#).await,
        BatchError::ServerError { status: 500 }
    );
}

#[tokio::test]
async fn transcribe_batch_does_not_retry_a_non_model_400() {
    assert_eq!(
        batch_error(400, r#"{"detail":"invalid audio"}"#).await,
        BatchError::Rejected { status: 400 }
    );
}

#[tokio::test]
async fn transcribe_batch_retries_a_model_refusal_once_with_scribe_v2() {
    let server = serve(vec![
        (400, r#"{"detail":{"message":"model not found"}}"#),
        (200, r#"{"text":"merhaba"}"#),
    ])
    .await;
    let wav = mono_wav(&[1, -2]);
    let transcript = batch_call(&server.base, &wav, None, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(transcript.text, "merhaba");
    assert_eq!(transcript.model, BATCH_FALLBACK_MODEL);

    server.handle.await.unwrap();
    let requests = server.captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        multipart_field(&requests[0].body, "model_id").as_deref(),
        Some(BATCH_MODEL)
    );
    assert_eq!(
        multipart_field(&requests[1].body, "model_id").as_deref(),
        Some(BATCH_FALLBACK_MODEL)
    );
}

#[tokio::test]
async fn transcribe_batch_reports_both_models_when_the_fallback_is_refused_too() {
    let server = serve(vec![
        (400, r#"{"detail":{"message":"model not found"}}"#),
        (404, r#"{"detail":"model not found"}"#),
    ])
    .await;
    let wav = mono_wav(&[1, -2]);
    let error = batch_call(&server.base, &wav, None, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        BatchError::ModelRefused { status: 404, .. }
    ));
    let message = error.to_string();
    assert!(message.contains(BATCH_MODEL), "{message}");
    assert!(message.contains(BATCH_FALLBACK_MODEL), "{message}");
    server.handle.await.unwrap();
}

#[tokio::test]
async fn transcribe_batch_rejects_a_response_without_text() {
    let server = serve(vec![(200, r#"{"language_code":"tr"}"#)]).await;
    let wav = mono_wav(&[1, -2]);
    let error = batch_call(&server.base, &wav, None, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(error, BatchError::BadResponse);
    server.handle.await.unwrap();
}

#[tokio::test]
async fn transcribe_batch_maps_a_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/v1/speech-to-text",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut stream).await;
        // Hold the socket open without answering.
        tokio::time::sleep(Duration::from_secs(10)).await;
    });

    let wav = mono_wav(&[1, -2]);
    let started = Instant::now();
    let error = batch_call(&base, &wav, None, Duration::from_millis(200))
        .await
        .unwrap_err();
    assert_eq!(error, BatchError::Timeout);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the timeout must be bounded: {:?}",
        started.elapsed()
    );
    server.abort();
}

#[tokio::test]
async fn batch_errors_never_echo_the_response_body_or_key() {
    let server = serve(vec![(
        401,
        r#"{"detail":"invalid api key test-key secret-body"}"#,
    )])
    .await;
    let wav = mono_wav(&[1, -2]);
    let error = batch_call(&server.base, &wav, None, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(error, BatchError::Unauthorized);
    let text = format!("{error:?} {error}");
    assert!(!text.contains(KEY), "{text}");
    assert!(!text.contains("secret-body"), "{text}");
    server.handle.await.unwrap();
}

// ---------------------------------------------------------------------------
// Realtime file transcription
// ---------------------------------------------------------------------------

fn options() -> LiveOptions {
    LiveOptions {
        language: Some("tr".to_string()),
        ..LiveOptions::default()
    }
}

fn realtime_provider(base: String) -> ScribeProvider {
    ScribeProvider::new().with_realtime_url(base)
}

fn pcm_message(message: &Message) -> Value {
    let text = message.to_text().expect("a text WebSocket message");
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn transcribe_realtime_file_streams_pcm16_chunks_then_commits() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "ws://{}/v1/speech-to-text/realtime",
        listener.local_addr().unwrap()
    );

    let samples: Vec<i16> = (0..CHUNK_SAMPLES + 5)
        .map(|index| (index as i16).wrapping_mul(3).wrapping_sub(100))
        .collect();
    let samples_for_server = samples.clone();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s-1"}"#,
            ))
            .await
            .unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"partial_transcript","text":"mer"}"#,
            ))
            .await
            .unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"committed_transcript","text":"merhaba"}"#,
            ))
            .await
            .unwrap();

        let expected = [
            &samples_for_server[..CHUNK_SAMPLES],
            &samples_for_server[CHUNK_SAMPLES..],
        ];
        for chunk in expected {
            let message = socket.next().await.unwrap().unwrap();
            let value = pcm_message(&message);
            assert_eq!(value["message_type"], "input_audio_chunk");
            assert_eq!(value["sample_rate"].as_u64(), Some(16_000));
            assert_eq!(value["commit"].as_bool(), Some(false));
            let decoded = STANDARD
                .decode(value["audio_base_64"].as_str().unwrap())
                .unwrap();
            assert_eq!(decoded, pcm(chunk));
        }

        let commit = socket.next().await.unwrap().unwrap();
        let value = pcm_message(&commit);
        assert_eq!(value["message_type"], "input_audio_chunk");
        assert_eq!(value["commit"].as_bool(), Some(true));
        assert_eq!(value["audio_base_64"].as_str(), Some(""));
        socket
            .send(Message::text(
                r#"{"message_type":"committed_transcript","text":"son"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let mut events = Vec::new();
    let transcript = realtime_provider(base)
        .transcribe_realtime_file(
            &audio(samples),
            &options(),
            &key(),
            Pace::None,
            &mut |event| events.push(event),
        )
        .await
        .unwrap();

    assert_eq!(
        transcript.segments,
        vec!["merhaba".to_string(), "son".to_string()]
    );
    assert_eq!(join_segments(&transcript.segments), "merhaba son");
    assert_eq!(transcript.model, "scribe_v3_live");
    assert_eq!(
        events,
        vec![
            TranscriptEvent::Partial("mer".to_string()),
            TranscriptEvent::Committed("merhaba".to_string()),
            TranscriptEvent::Committed("son".to_string()),
        ]
    );
    server.await.unwrap();
}

#[tokio::test]
async fn transcribe_realtime_file_pace_none_does_not_wait_100_ms_per_chunk() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "ws://{}/v1/speech-to-text/realtime",
        listener.local_addr().unwrap()
    );
    let chunks = 20usize;

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        for _ in 0..chunks {
            let message = socket.next().await.unwrap().unwrap();
            let value = pcm_message(&message);
            assert_eq!(value["message_type"], "input_audio_chunk");
        }
        let commit = socket.next().await.unwrap().unwrap();
        let value = pcm_message(&commit);
        assert_eq!(value["message_type"], "input_audio_chunk");
        assert_eq!(value["commit"].as_bool(), Some(true));
        assert_eq!(value["audio_base_64"].as_str(), Some(""));
        socket
            .send(Message::text(
                r#"{"message_type":"committed_transcript","text":"done"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let samples = vec![0i16; CHUNK_SAMPLES * chunks];
    let started = Instant::now();
    let transcript = realtime_provider(base)
        .transcribe_realtime_file(&audio(samples), &options(), &key(), Pace::None, &mut |_| {})
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(transcript.segments, vec!["done".to_string()]);
    assert!(
        elapsed < Duration::from_secs(1),
        "pace=none took {elapsed:?}; it must not sleep 100 ms per chunk"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn transcribe_realtime_file_surfaces_a_server_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "ws://{}/v1/speech-to-text/realtime",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"error","error":"auth_error"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let error = realtime_provider(base)
        .transcribe_realtime_file(
            &audio(Vec::new()),
            &options(),
            &key(),
            Pace::None,
            &mut |_| {},
        )
        .await
        .unwrap_err();
    match error {
        ProviderError::Server(error) => {
            assert_eq!(error.code, "auth_error");
            assert!(error.sentence.contains("API key"));
        }
        other => panic!("expected a server error, got {other:?}"),
    }
    server.abort();
}

#[tokio::test]
async fn transcribe_realtime_file_reports_an_early_close() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "ws://{}/v1/speech-to-text/realtime",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.close(None).await.unwrap();
    });
    let error = realtime_provider(base)
        .transcribe_realtime_file(
            &audio(vec![0i16; CHUNK_SAMPLES]),
            &options(),
            &key(),
            Pace::None,
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ProviderError::Transport(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("closed before the audio finished")
    );
    server.await.unwrap();
}
