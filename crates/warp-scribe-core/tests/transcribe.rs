//! T33: `warp-scribe-cli transcribe` parser, WAV validation and provider file
//! transcription against local HTTP and WebSocket servers. No live API, app,
//! microphone or owner key is touched; all keys are local test strings.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

use warp_scribe_core::audio::{CHUNK_SAMPLES, SAMPLE_RATE};
use warp_scribe_core::key::ApiKey;
use warp_scribe_core::paths::Paths;
use warp_scribe_core::provider::ScribeProvider;
use warp_scribe_core::settings::Settings;
use warp_scribe_core::transcribe::{
    self, BATCH_FALLBACK_MODEL, BATCH_MODEL, EventRecord, Mode, Options, Pace, Transcription,
    UsageError, parse_args,
};

const KEY: &str = "test-key-transcribe-only";

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn pcm(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

fn mono_wav(samples: &[i16]) -> Vec<u8> {
    let data = pcm(samples);
    let mut bytes = Vec::with_capacity(44 + data.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&data);
    bytes
}

fn key() -> ApiKey {
    ApiKey::new(KEY).unwrap()
}

fn temporary_paths() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_home(dir.path());
    (dir, paths)
}

// ---------------------------------------------------------------------------
// Flags and output shapes
// ---------------------------------------------------------------------------

#[test]
fn transcribe_cli_defaults_to_realtime_and_validates_options() {
    let options = parse_args(args(&["--file", "take.wav"])).unwrap();
    assert_eq!(options.mode, Mode::Realtime);
    assert_eq!(options.pace, Pace::Realtime);
    assert!(!options.json);
    assert!(!options.events);

    let options = parse_args(args(&[
        "--file=take.wav",
        "--mode=batch",
        "--json",
        "--events",
        "--pace=none",
    ]))
    .unwrap();
    assert_eq!(options.mode, Mode::Batch);
    assert_eq!(options.pace, Pace::None);
    assert!(options.json);
    assert!(options.events);
    assert_eq!(options.file.to_string_lossy(), "take.wav");

    assert_eq!(parse_args(Vec::new()).unwrap_err(), UsageError::MissingFile);
    assert!(matches!(
        parse_args(args(&["--file", "x.wav", "--mode", "live"])),
        Err(UsageError::InvalidMode(_))
    ));
    assert!(matches!(
        parse_args(args(&["--file", "x.wav", "--pace", "fast"])),
        Err(UsageError::InvalidPace(_))
    ));
    assert!(matches!(
        parse_args(args(&["--file", "x.wav", "--bogus"])),
        Err(UsageError::Unexpected(_))
    ));
    assert_eq!(
        parse_args(args(&["--file"])).unwrap_err(),
        UsageError::MissingValue("--file".to_string())
    );
}

#[test]
fn transcribe_json_has_an_error_only_on_failure() {
    let success = Transcription {
        text: "merhaba".to_string(),
        segments: vec!["merhaba".to_string()],
        model: BATCH_MODEL.to_string(),
        duration_s: 0.2,
        error: None,
    };
    let value: Value = serde_json::from_str(&success.to_json()).unwrap();
    assert_eq!(value["text"], "merhaba");
    assert_eq!(value["segments"], serde_json::json!(["merhaba"]));
    assert_eq!(value["model"], BATCH_MODEL);
    assert_eq!(value["duration_s"].as_f64(), Some(0.2));
    assert!(value.get("error").is_none());

    let failure = Transcription {
        text: String::new(),
        segments: Vec::new(),
        model: BATCH_MODEL.to_string(),
        duration_s: 0.2,
        error: Some("boom".to_string()),
    };
    let value: Value = serde_json::from_str(&failure.to_json()).unwrap();
    assert_eq!(value["error"], "boom");
}

#[test]
fn event_lines_are_single_line_and_stable() {
    assert_eq!(
        EventRecord::Partial("mer\nhaba".to_string()).line(),
        "partial: mer haba"
    );
    assert_eq!(
        EventRecord::Committed("son".to_string()).line(),
        "committed: son"
    );
    assert_eq!(
        EventRecord::Error("line one\nline two".to_string()).line(),
        "error: line one line two"
    );
}

// ---------------------------------------------------------------------------
// Local HTTP server for batch mode
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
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
        assert!(read > 0, "connection closed before request headers");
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

async fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    let _ = stream.shutdown().await;
}

async fn serve_batch(
    responses: Vec<(u16, &'static str)>,
) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/v1/speech-to-text",
        listener.local_addr().unwrap()
    );
    let captured = Arc::new(Mutex::new(Vec::new()));
    let server_captured = captured.clone();
    tokio::spawn(async move {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            server_captured.lock().unwrap().push(request);
            respond(&mut stream, status, body).await;
        }
    });
    (base, captured)
}

fn multipart_field(body: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let marker = format!("name=\"{name}\"");
    let start = text.find(&marker)?;
    let rest = &text[start + marker.len()..];
    let value_start = rest.find("\r\n\r\n")? + 4;
    let tail = &rest[value_start..];
    let end = tail.find("\r\n--").unwrap_or(tail.len());
    Some(tail[..end].trim_end_matches(['\r', '\n']).to_string())
}

// ---------------------------------------------------------------------------
// Batch runner
// ---------------------------------------------------------------------------

#[tokio::test]
async fn transcribe_batch_posts_the_wav_and_returns_the_stable_shape() {
    let (base, captured) = serve_batch(vec![(200, r#"{"text":"merhaba dünya"}"#)]).await;
    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&[1, -2, 300, 400])).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Batch,
        json: true,
        events: false,
        pace: Pace::Realtime,
    };
    let provider = ScribeProvider::with_endpoints("ws://127.0.0.1:1/unused", base)
        .with_batch_timeout(Duration::from_secs(5));
    let settings = Settings::default();
    let mut events = Vec::new();

    let result = transcribe::run(
        &options,
        &settings,
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;

    assert!(result.success, "{:?}", result.output);
    assert_eq!(result.output.text, "merhaba dünya");
    assert_eq!(result.output.segments, vec!["merhaba dünya".to_string()]);
    assert_eq!(result.output.model, BATCH_MODEL);
    assert!((result.output.duration_s - 0.00025).abs() < 1e-9);
    assert!(result.output.error.is_none());
    assert!(events.is_empty(), "batch must not emit realtime events");
    let value: Value = serde_json::from_str(&result.output.to_json()).unwrap();
    assert_eq!(value["text"], "merhaba dünya");
    assert!(value.get("error").is_none());

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/speech-to-text");
    assert_eq!(
        request.headers.get("xi-api-key").map(String::as_str),
        Some(KEY)
    );
    assert_eq!(
        multipart_field(&request.body, "model_id").as_deref(),
        Some(BATCH_MODEL)
    );
    assert_eq!(
        multipart_field(&request.body, "tag_audio_events").as_deref(),
        Some("false")
    );
    assert_eq!(multipart_field(&request.body, "language_code"), None);
    let body_text = String::from_utf8_lossy(&request.body);
    assert!(body_text.contains("filename=\"sample.wav\""));
    assert!(find(&request.body, &mono_wav(&[1, -2, 300, 400])).is_some());
}

#[tokio::test]
async fn transcribe_batch_retries_a_model_refusal_with_the_fallback_model() {
    let (base, captured) = serve_batch(vec![
        (400, r#"{"detail":{"message":"model not found"}}"#),
        (200, r#"{"text":"merhaba"}"#),
    ])
    .await;
    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&[1, -2])).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Batch,
        json: false,
        events: false,
        pace: Pace::Realtime,
    };
    let provider = ScribeProvider::with_endpoints("ws://127.0.0.1:1/unused", base)
        .with_batch_timeout(Duration::from_secs(5));
    let mut events = Vec::new();

    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;

    assert!(result.success, "{:?}", result.output);
    assert_eq!(result.output.text, "merhaba");
    assert_eq!(result.output.model, BATCH_FALLBACK_MODEL);
    let requests = captured.lock().unwrap();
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
async fn transcribe_batch_failure_keeps_json_parseable_and_mentions_auth() {
    let (base, _) = serve_batch(vec![(401, r#"{"detail":"invalid api key"}"#)]).await;
    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&[1, -2])).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Batch,
        json: true,
        events: false,
        pace: Pace::Realtime,
    };
    let provider = ScribeProvider::with_endpoints("ws://127.0.0.1:1/unused", base)
        .with_batch_timeout(Duration::from_secs(5));
    let mut events = Vec::new();

    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;

    assert!(!result.success);
    let value: Value = serde_json::from_str(&result.output.to_json()).unwrap();
    assert_eq!(value["text"], "");
    assert_eq!(value["segments"], serde_json::json!([]));
    assert_eq!(value["model"], BATCH_MODEL);
    assert!(value["duration_s"].as_f64().unwrap() > 0.0);
    let error = value["error"].as_str().unwrap();
    assert!(error.contains("API key"), "{error}");
    assert!(!error.contains(KEY));
}

// ---------------------------------------------------------------------------
// Realtime runner against a local WebSocket server
// ---------------------------------------------------------------------------

fn pcm_message(message: &Message) -> Value {
    let text = message.to_text().expect("a text WebSocket message");
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn transcribe_realtime_streams_chunks_emits_events_and_collects_segments() {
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
                r#"{"message_type":"session_started","session_id":"s-file"}"#,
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

    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&samples)).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Realtime,
        json: true,
        events: true,
        pace: Pace::None,
    };
    let provider = ScribeProvider::with_endpoints(base, "http://127.0.0.1:1/unused")
        .with_drain_quiet(Duration::from_millis(20))
        .with_drain_timeout(Duration::from_millis(500));
    let mut events = Vec::new();

    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;

    assert!(result.success, "{:?}", result.output);
    assert_eq!(result.output.text, "merhaba son");
    assert_eq!(
        result.output.segments,
        vec!["merhaba".to_string(), "son".to_string()]
    );
    assert_eq!(result.output.model, "scribe_v3_live");
    assert!((result.output.duration_s - 0.100_312_5).abs() < 1e-6);
    assert!(result.output.error.is_none());
    let event_text = String::from_utf8(events).unwrap();
    let lines: Vec<&str> = event_text.lines().collect();
    assert!(lines.contains(&"partial: mer"), "{event_text}");
    assert!(lines.contains(&"committed: merhaba"), "{event_text}");
    assert!(lines.contains(&"committed: son"), "{event_text}");
    assert!(!event_text.contains("session_started"), "{event_text}");
    server.await.unwrap();
}

#[tokio::test]
async fn transcribe_realtime_pace_realtime_waits_between_chunks() {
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
                r#"{"message_type":"session_started","session_id":"s-pace"}"#,
            ))
            .await
            .unwrap();
        for _ in 0..2 {
            let message = socket.next().await.unwrap().unwrap();
            let value = pcm_message(&message);
            assert_eq!(value["message_type"], "input_audio_chunk");
            assert_eq!(value["commit"].as_bool(), Some(false));
        }
        let commit = socket.next().await.unwrap().unwrap();
        let value = pcm_message(&commit);
        assert_eq!(value["commit"].as_bool(), Some(true));
        socket
            .send(Message::text(
                r#"{"message_type":"committed_transcript","text":"yavas"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    let samples = vec![0i16; CHUNK_SAMPLES * 2];
    std::fs::write(&wav_path, mono_wav(&samples)).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Realtime,
        json: false,
        events: false,
        pace: Pace::Realtime,
    };
    let provider = ScribeProvider::with_endpoints(base, "http://127.0.0.1:1/unused")
        .with_drain_quiet(Duration::from_millis(20))
        .with_drain_timeout(Duration::from_millis(500));
    let mut events = Vec::new();
    let started = std::time::Instant::now();

    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;

    let elapsed = started.elapsed();
    assert!(result.success, "{:?}", result.output);
    assert_eq!(result.output.text, "yavas");
    assert!(
        elapsed >= Duration::from_millis(80),
        "pace=realtime should wait ~100 ms between chunks, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "pacing took too long: {elapsed:?}"
    );
    server.abort();
}

#[tokio::test]
async fn transcribe_realtime_error_emits_error_event_and_failure_shape() {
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
                r#"{"message_type":"session_started","session_id":"s-err"}"#,
            ))
            .await
            .unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"error","error":"auth_error"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&[0i16; 8])).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Realtime,
        json: true,
        events: true,
        pace: Pace::None,
    };
    let provider = ScribeProvider::with_endpoints(base, "http://127.0.0.1:1/unused")
        .with_drain_quiet(Duration::from_millis(20))
        .with_drain_timeout(Duration::from_millis(500));
    let mut events = Vec::new();

    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;

    assert!(!result.success, "{:?}", result.output);
    let value: Value = serde_json::from_str(&result.output.to_json()).unwrap();
    assert_eq!(value["text"], "");
    assert_eq!(value["segments"], serde_json::json!([]));
    assert_eq!(value["model"], "scribe_v3_live");
    let error = value["error"].as_str().unwrap();
    assert!(error.contains("API key"), "{error}");
    let event_text = String::from_utf8(events).unwrap();
    let last = event_text.lines().last().unwrap_or("");
    assert!(last.starts_with("error: "), "{event_text}");
    assert!(!event_text.contains(KEY));
    server.abort();
}

// ---------------------------------------------------------------------------
// Setup failures and the blocking wrapper
// ---------------------------------------------------------------------------

#[tokio::test]
async fn transcribe_missing_key_and_invalid_wav_are_safe_failure_results() {
    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&[0i16; 1_600])).unwrap();
    let provider =
        ScribeProvider::with_endpoints("ws://127.0.0.1:1/unused", "http://127.0.0.1:1/unused");
    let mut events = Vec::new();

    // Missing key: no provider/network use, duration still comes from the WAV.
    let options = Options {
        file: wav_path.clone(),
        mode: Mode::Realtime,
        json: true,
        events: true,
        pace: Pace::None,
    };
    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        None,
        &provider,
        &mut events,
    )
    .await;
    assert!(!result.success);
    let value: Value = serde_json::from_str(&result.output.to_json()).unwrap();
    assert!((value["duration_s"].as_f64().unwrap() - 0.1).abs() < 1e-9);
    assert!(value["error"].as_str().unwrap().contains("API key"));
    assert!(value["error"].as_str().unwrap().contains("config check"));
    assert!(
        events.is_empty(),
        "no realtime events before a session exists"
    );

    // Invalid WAV: clear failure, duration 0, model still named.
    let bad = dir.path().join("bad.wav");
    std::fs::write(&bad, b"not a wave file").unwrap();
    let options = Options {
        file: bad,
        mode: Mode::Batch,
        json: true,
        events: false,
        pace: Pace::Realtime,
    };
    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        Some(&key()),
        &provider,
        &mut events,
    )
    .await;
    assert!(!result.success);
    let value: Value = serde_json::from_str(&result.output.to_json()).unwrap();
    assert_eq!(value["duration_s"].as_f64(), Some(0.0));
    assert_eq!(value["model"], BATCH_MODEL);
    assert!(value["error"].as_str().unwrap().contains("WAV"));
}

#[test]
fn run_blocking_works_without_an_existing_runtime() {
    let (dir, paths) = temporary_paths();
    let wav_path = dir.path().join("sample.wav");
    std::fs::write(&wav_path, mono_wav(&[0i16; 1_600])).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Realtime,
        json: true,
        events: false,
        pace: Pace::None,
    };
    let provider =
        ScribeProvider::with_endpoints("ws://127.0.0.1:1/unused", "http://127.0.0.1:1/unused");
    let mut events = Vec::new();
    let result = transcribe::run_blocking(
        &options,
        &Settings::default(),
        &paths,
        None,
        &provider,
        &mut events,
    );
    assert!(!result.success);
    assert!(result.output.failed());
    assert!(result.output.error.unwrap().contains("API key"));
}

#[test]
fn setup_failure_model_and_json_are_stable_for_both_modes() {
    let batch = Options {
        file: std::path::PathBuf::from("x.wav"),
        mode: Mode::Batch,
        json: true,
        events: false,
        pace: Pace::Realtime,
    };
    let realtime = Options {
        mode: Mode::Realtime,
        ..batch.clone()
    };
    assert_eq!(
        transcribe::requested_model(&batch, &Settings::default()),
        BATCH_MODEL
    );
    assert_eq!(
        transcribe::requested_model(&realtime, &Settings::default()),
        "scribe_v3_live"
    );
    let failed = transcribe::failure(BATCH_MODEL.to_string(), 0.0, "setup failed".to_string());
    let value: Value = serde_json::from_str(&failed.output.to_json()).unwrap();
    assert_eq!(value["duration_s"].as_f64(), Some(0.0));
    assert_eq!(value["error"], "setup failed");
}
