//! T13: the provider seam and the Scribe Realtime protocol against local
//! WebSocket servers. No ElevenLabs call and no real API key in CI.
//!
//! Ported from omarchy-scribe's `tests/realtime.rs` (MIT; see NOTICE), with
//! the free realtime `verify-key` handshake, redaction and seam coverage added.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use url::Url;

use warp_scribe_core::key::ApiKey;
use warp_scribe_core::provider::scribe::url_for;
use warp_scribe_core::provider::{
    BatchOptions, KeyCheck, LiveOptions, LiveSession, ProviderError, ProviderFuture,
    ScribeProvider, TranscriptEvent, TranscriptionProvider, context_tail,
};
use warp_scribe_core::settings::Settings;

const KEY: &str = "test-key";

#[derive(Default)]
struct Captured {
    uri: String,
    api_key: Option<String>,
    user_agent: Option<String>,
}

fn key() -> ApiKey {
    ApiKey::new(KEY).unwrap()
}

fn options() -> LiveOptions {
    LiveOptions {
        language: Some("tr".to_string()),
        ..LiveOptions::default()
    }
}

#[expect(
    clippy::result_large_err,
    reason = "the tokio-tungstenite handshake callback fixes this Result shape"
)]
fn callback(
    captured: Arc<Mutex<Captured>>,
) -> impl FnOnce(&Request, Response) -> Result<Response, ErrorResponse> {
    move |request, response| {
        let mut captured = captured.lock().unwrap();
        captured.uri = request.uri().to_string();
        captured.api_key = request
            .headers()
            .get("xi-api-key")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        captured.user_agent = request
            .headers()
            .get("user-agent")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        Ok(response)
    }
}

fn query(captured: &Captured) -> HashMap<String, String> {
    Url::parse(&format!("ws://localhost{}", captured.uri))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

async fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await.unwrap();
        if read == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    request
}

async fn reject_handshake(mut stream: TcpStream, status: &str, body: &str) {
    let _ = read_request(&mut stream).await;
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn ws_base(listener: &TcpListener) -> String {
    format!(
        "ws://{}/v1/speech-to-text/realtime",
        listener.local_addr().unwrap()
    )
}

fn provider(base: String) -> ScribeProvider {
    ScribeProvider::new().with_realtime_url(base)
}

// ---------------------------------------------------------------------------
// URL and option rules
// ---------------------------------------------------------------------------

#[test]
fn url_carries_the_protocol_parameters() {
    let url = url_for("wss://example.test/realtime", &options(), "scribe_v3_live").unwrap();
    let pairs: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs["model_id"], "scribe_v3_live");
    assert_eq!(pairs["audio_format"], "pcm_16000");
    assert_eq!(pairs["commit_strategy"], "vad");
    assert_eq!(pairs["vad_silence_threshold_secs"], "1");
    assert_eq!(pairs["language_code"], "tr");
    assert_eq!(pairs["include_timestamps"], "false");
}

#[test]
fn auto_language_is_omitted_and_settings_translate_to_options() {
    let url = url_for(
        "wss://example.test/realtime",
        &LiveOptions::default(),
        "scribe_v3_live",
    )
    .unwrap();
    let query = url.query().unwrap();
    assert!(!query.contains("language_code"), "{query}");

    let default_settings = LiveOptions::from_settings(&Settings::default());
    assert_eq!(default_settings.language, None);
    assert_eq!(default_settings.model, "scribe_v3_live");
    assert_eq!(default_settings.commit, "turn_prediction");
    assert_eq!(default_settings.vad_silence_threshold_secs, 2.5);
    assert!(default_settings.keyterms.is_empty());

    let settings = Settings {
        language: "tr".to_string(),
        keyterms: vec!["Omarchy".to_string()],
        secondary_languages: vec!["en".to_string()],
        filter_background_audio: true,
        multilang_mode: true,
        keepalive_interval_ms: 1000,
        ..Settings::default()
    };
    let translated = LiveOptions::from_settings(&settings);
    assert_eq!(translated.language.as_deref(), Some("tr"));
    assert_eq!(translated.keyterms, vec!["Omarchy"]);
    assert_eq!(translated.secondary_languages, vec!["en"]);
    assert!(translated.filter_background_audio);
    assert!(translated.multilang_mode);
    assert_eq!(translated.keepalive_interval_ms, 1000);
}

#[test]
fn turn_prediction_is_downgraded_for_a_model_that_cannot_run_it() {
    let options = LiveOptions {
        commit: "turn_prediction".to_string(),
        ..LiveOptions::default()
    };
    let v3 = url_for("wss://example.test/realtime", &options, "scribe_v3_live").unwrap();
    let pairs: HashMap<_, _> = v3.query_pairs().into_owned().collect();
    assert_eq!(pairs["commit_strategy"], "turn_prediction");

    let v2 = url_for(
        "wss://example.test/realtime",
        &options,
        "scribe_v2_realtime",
    )
    .unwrap();
    let pairs: HashMap<_, _> = v2.query_pairs().into_owned().collect();
    assert_eq!(pairs["commit_strategy"], "vad");

    let manual = LiveOptions {
        commit: "manual".to_string(),
        ..LiveOptions::default()
    };
    let v2 = url_for("wss://example.test/realtime", &manual, "scribe_v2_realtime").unwrap();
    let pairs: HashMap<_, _> = v2.query_pairs().into_owned().collect();
    assert_eq!(pairs["commit_strategy"], "manual");
}

#[test]
fn vocabulary_and_language_hints_are_repeated_parameters() {
    let options = LiveOptions {
        language: Some("tr".to_string()),
        secondary_languages: vec!["en".to_string(), "de".to_string()],
        keyterms: vec!["Omarchy".to_string(), "DeepSeek".to_string()],
        ..LiveOptions::default()
    };
    let url = url_for("wss://example.test/realtime", &options, "scribe_v3_live").unwrap();
    let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let values = |name: &str| -> Vec<String> {
        pairs
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .collect()
    };
    assert_eq!(values("secondary_languages"), vec!["en", "de"]);
    assert_eq!(values("keyterms"), vec!["Omarchy", "DeepSeek"]);
    assert_eq!(values("language_code"), vec!["tr"]);
}

#[test]
fn v3_only_options_are_omitted_from_the_fallback_url() {
    let options = LiveOptions {
        filter_background_audio: true,
        multilang_mode: true,
        keepalive_interval_ms: 1_000,
        ..LiveOptions::default()
    };
    let v3 = url_for("wss://example.test/realtime", &options, "scribe_v3_live").unwrap();
    let query = v3.query().unwrap();
    assert!(query.contains("filter_background_audio=true"), "{query}");
    assert!(query.contains("multilang_mode=true"), "{query}");
    assert!(query.contains("keepalive_interval_ms=1000"), "{query}");

    let v2 = url_for(
        "wss://example.test/realtime",
        &options,
        "scribe_v2_realtime",
    )
    .unwrap();
    let query = v2.query().unwrap();
    assert!(!query.contains("filter_background_audio"), "{query}");
    assert!(!query.contains("multilang_mode"), "{query}");
    assert!(!query.contains("keepalive_interval_ms"), "{query}");
}

#[test]
fn reconnect_context_tail_keeps_the_last_fifty_characters() {
    assert_eq!(context_tail(None, None), None);
    assert_eq!(context_tail(Some("   "), Some("")), None);
    assert_eq!(
        context_tail(Some("merhaba"), Some("dünya")),
        Some("merhaba dünya".to_string())
    );
    let long = "a".repeat(80);
    let tail = context_tail(Some(&long), None).unwrap();
    assert_eq!(tail.chars().count(), 50);
    assert_eq!(tail, "a".repeat(50));
    let mixed = context_tail(Some(&"b".repeat(45)), Some(&"c".repeat(20))).unwrap();
    assert_eq!(mixed.chars().count(), 50);
    assert!(mixed.ends_with(&"c".repeat(20)));
}

// ---------------------------------------------------------------------------
// Live session protocol
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sends_audio_then_commit_and_reads_scripted_events() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let captured = Arc::new(Mutex::new(Captured::default()));
    let server_captured = captured.clone();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(stream, callback(server_captured))
            .await
            .unwrap();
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

        let audio = socket.next().await.unwrap().unwrap();
        let audio: Value = serde_json::from_str(audio.to_text().unwrap()).unwrap();
        assert_eq!(audio["message_type"], "input_audio_chunk");
        assert_eq!(audio["sample_rate"].as_u64(), Some(16_000));
        assert_eq!(audio["commit"].as_bool(), Some(false));
        let decoded = STANDARD
            .decode(audio["audio_base_64"].as_str().unwrap())
            .unwrap();
        assert_eq!(decoded, vec![1, 0, 0xfe, 0xff]);
        assert!(audio.get("previous_text").is_none());

        let commit = socket.next().await.unwrap().unwrap();
        let commit: Value = serde_json::from_str(commit.to_text().unwrap()).unwrap();
        assert_eq!(commit["message_type"], "input_audio_chunk");
        assert_eq!(commit["commit"].as_bool(), Some(true));
        assert_eq!(commit["audio_base_64"].as_str(), Some(""));
        socket
            .send(Message::text(
                r#"{"message_type":"committed_transcript","text":"son"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    assert_eq!(client.model(), "scribe_v3_live");
    assert_eq!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string()
        })
    );
    assert_eq!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::Partial("mer".to_string()))
    );
    assert_eq!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::Committed("merhaba".to_string()))
    );

    client.send_audio(&[1, -2]).await.unwrap();
    assert_eq!(client.stop_and_drain().await.unwrap(), vec!["son"]);
    server.await.unwrap();

    let captured = captured.lock().unwrap();
    assert_eq!(captured.api_key.as_deref(), Some(KEY));
    assert!(
        captured
            .user_agent
            .as_deref()
            .unwrap()
            .starts_with("warp-scribe/"),
        "{:?}",
        captured.user_agent
    );
    let query = query(&captured);
    assert_eq!(query["model_id"], "scribe_v3_live");
    assert_eq!(query["audio_format"], "pcm_16000");
    assert_eq!(query["commit_strategy"], "vad");
    assert_eq!(query["language_code"], "tr");
    assert_eq!(query["include_timestamps"], "false");
}

#[tokio::test]
async fn final_and_timestamped_messages_normalize_to_committed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        for text in [
            r#"{"message_type":"session_started","session_id":"s"}"#,
            r#"{"message_type":"final_transcript","text":"eski"}"#,
            r#"{"message_type":"committed_transcript_with_timestamps","text":"yeni"}"#,
            r#"{"message_type":"future_message","x":1}"#,
            r#"{"message_type":"partial_transcript","text":"ara"}"#,
        ] {
            socket.send(Message::text(text)).await.unwrap();
        }
        let _ = socket.next().await;
    });
    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    assert!(matches!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    assert_eq!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::Committed("eski".to_string()))
    );
    assert_eq!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::Committed("yeni".to_string()))
    );
    assert_eq!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::Partial("ara".to_string()))
    );
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn a_rejected_model_retries_once_with_the_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let captured = Arc::new(Mutex::new(Captured::default()));
    let server_captured = captured.clone();

    let server = tokio::spawn(async move {
        let (first, _) = listener.accept().await.unwrap();
        reject_handshake(first, "400 Bad Request", "model not found").await;

        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(stream, callback(server_captured))
            .await
            .unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s-2"}"#,
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    assert_eq!(client.model(), "scribe_v2_realtime");
    assert!(matches!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    client.close().await;
    server.await.unwrap();

    let captured = captured.lock().unwrap();
    assert_eq!(query(&captured)["model_id"], "scribe_v2_realtime");
}

#[tokio::test]
async fn an_error_event_becomes_a_user_sentence_without_the_key() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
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

    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    let error = client.next_event().await.unwrap_err();
    match &error {
        ProviderError::Server(server) => {
            assert_eq!(server.code, "auth_error");
            assert!(server.sentence.contains("API key"));
        }
        other => panic!("expected a server error, got {other:?}"),
    }
    let text = format!("{error:?} {error}");
    assert!(!text.contains(KEY), "{text}");
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn a_server_echoing_the_key_in_an_error_code_is_redacted() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(format!(
                r#"{{"message_type":"error","error":"auth_error {KEY}"}}"#
            )))
            .await
            .unwrap();
        let _ = socket.next().await;
    });

    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    let error = client.next_event().await.unwrap_err();
    let text = format!("{error:?} {error}");
    assert!(!text.contains(KEY), "the echoed key leaked: {text}");
    if let ProviderError::Server(server) = &error {
        assert!(!server.code.contains(KEY));
        assert!(server.code.contains("<redacted>"), "{}", server.code);
    } else {
        panic!("expected a server error, got {error:?}");
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn a_handshake_echoing_the_key_is_redacted() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let body = format!("bad\nkey\t{KEY}\u{0000}tail");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        reject_handshake(stream, "401 Unauthorized", &body).await;
    });

    let error = provider(base)
        .connect(&options(), &key())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ProviderError::Handshake { status: 401, .. }
    ));
    let text = format!("{error:?} {error}");
    assert!(!text.contains(KEY), "the echoed key leaked: {text}");
    assert!(text.contains("<redacted>"), "{text}");
    assert!(
        !text.chars().any(char::is_control),
        "remote handshake controls must not reach logs/toasts: {text:?}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn bad_server_messages_are_protocol_errors_without_transcript_text() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text("not json secret transcript"))
            .await
            .unwrap();
        let _ = socket.next().await;
    });
    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    let error = client.next_event().await.unwrap_err();
    assert!(matches!(error, ProviderError::Protocol(_)));
    assert!(!error.to_string().contains("secret transcript"));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn previous_text_rides_on_the_first_chunk_of_a_reconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s-9"}"#,
            ))
            .await
            .unwrap();

        let first = socket.next().await.unwrap().unwrap();
        let first: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
        assert_eq!(first["previous_text"], "merhaba dünya");

        let second = socket.next().await.unwrap().unwrap();
        let second: Value = serde_json::from_str(second.to_text().unwrap()).unwrap();
        assert!(
            second.get("previous_text").is_none(),
            "only the first chunk may carry context: {second}"
        );
        let _ = socket.next().await;
    });

    let mut client = provider(base)
        .connect_with_context(&options(), &key(), Some("merhaba dünya".to_string()))
        .await
        .unwrap();
    assert!(matches!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    client.send_audio(&[1, 2]).await.unwrap();
    client.send_audio(&[3, 4]).await.unwrap();
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn update_keyterms_sends_the_list_without_reconnecting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s-10"}"#,
            ))
            .await
            .unwrap();
        let update = socket.next().await.unwrap().unwrap();
        let update: Value = serde_json::from_str(update.to_text().unwrap()).unwrap();
        assert_eq!(update["message_type"], "update_keyterms");
        assert_eq!(update["keyterms"][0], "Omarchy");
        assert_eq!(update["keyterms"][1], "DeepSeek");
        let _ = socket.next().await;
    });

    let mut client = provider(base).connect(&options(), &key()).await.unwrap();
    assert!(matches!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    client
        .update_keyterms(&["Omarchy".to_string(), "DeepSeek".to_string()])
        .await
        .unwrap();
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn a_local_server_timeout_is_a_connect_error() {
    // A listener that accepts but never answers the WebSocket handshake.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
    });

    let started = Instant::now();
    let error = provider(base)
        .with_connect_timeout(Duration::from_millis(300))
        .connect(&options(), &key())
        .await
        .unwrap_err();
    assert!(matches!(error, ProviderError::Connect(_)), "{error:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "connect timeout was not bounded"
    );
    server.abort();
}

#[tokio::test]
async fn stop_and_drain_is_bounded_when_the_server_never_commits() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s"}"#,
            ))
            .await
            .unwrap();
        let _commit = socket.next().await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let mut client = provider(base)
        .with_drain_timeout(Duration::from_millis(150))
        .with_drain_quiet(Duration::from_millis(50))
        .connect(&options(), &key())
        .await
        .unwrap();
    assert!(matches!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    let started = Instant::now();
    assert_eq!(client.stop_and_drain().await.unwrap(), Vec::<String>::new());
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "drain was not bounded: {:?}",
        started.elapsed()
    );
    server.abort();
}

#[tokio::test]
async fn stop_and_drain_returns_after_the_quiet_window() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s"}"#,
            ))
            .await
            .unwrap();
        let _commit = socket.next().await.unwrap().unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"committed_transcript","text":"son"}"#,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let mut client = provider(base)
        .with_drain_timeout(Duration::from_secs(2))
        .with_drain_quiet(Duration::from_millis(80))
        .connect(&options(), &key())
        .await
        .unwrap();
    assert!(matches!(
        client.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    let started = Instant::now();
    assert_eq!(client.stop_and_drain().await.unwrap(), vec!["son"]);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "quiet drain took {:?}",
        started.elapsed()
    );
    server.abort();
}

// ---------------------------------------------------------------------------
// Free realtime verify-key handshake (no audio upload)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn verify_key_uses_a_session_started_handshake_and_sends_no_audio() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let received = Arc::new(Mutex::new(Vec::<Value>::new()));
    let server_received = received.clone();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(Message::text(
                    r#"{"message_type":"session_started","session_id":"s-verify"}"#,
                ))
                .await
                .unwrap();
            while let Ok(Some(Ok(message))) =
                tokio::time::timeout(Duration::from_secs(2), socket.next()).await
            {
                if let Ok(text) = message.to_text()
                    && let Ok(value) = serde_json::from_str::<Value>(text)
                {
                    server_received.lock().unwrap().push(value);
                }
            }
        }
    });

    let provider = provider(base);
    let verified = provider.verify_key(&options(), &key()).await.unwrap();
    assert_eq!(verified.model, "scribe_v3_live");
    assert_eq!(verified.session_id.as_deref(), Some("s-verify"));

    let check = provider.check_key(&options(), &key()).await;
    assert_eq!(
        check,
        KeyCheck::Valid {
            model: "scribe_v3_live".to_string()
        }
    );
    assert!(check.is_valid());
    assert_eq!(check.reason(), None);
    assert_eq!(check.line(), "valid");
    assert_eq!(check.to_string(), "valid");
    assert!(!format!("{check:?}").contains(KEY));

    server.await.unwrap();
    let received = received.lock().unwrap();
    assert!(
        received
            .iter()
            .all(|message| message["message_type"] != "input_audio_chunk"),
        "verify-key must not upload audio: {received:?}"
    );
}

#[tokio::test]
async fn verify_key_refuses_auth_error_without_the_key() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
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
    let check = provider(base).check_key(&options(), &key()).await;
    assert!(!check.is_valid());
    let reason = check.reason().unwrap().to_string();
    assert!(reason.contains("API key"), "{reason}");
    assert!(!reason.contains(KEY));
    let text = format!("{check:?} {check}");
    assert!(!text.contains(KEY));
    server.await.unwrap();
}

#[tokio::test]
async fn verify_key_reports_a_handshake_rejection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        reject_handshake(stream, "401 Unauthorized", "invalid api key").await;
    });
    let check = provider(base).check_key(&options(), &key()).await;
    assert!(!check.is_valid());
    let reason = check.reason().unwrap();
    assert!(reason.contains("401"), "{reason}");
    assert!(!reason.contains(KEY));
    server.await.unwrap();
}

#[tokio::test]
async fn verify_key_reports_a_closed_connection_before_session_started() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.close(None).await.unwrap();
    });
    let check = provider(base).check_key(&options(), &key()).await;
    assert!(!check.is_valid());
    let reason = check.reason().unwrap();
    assert!(reason.contains("closed the connection"), "{reason}");
    server.await.unwrap();
}

#[tokio::test]
async fn verify_key_times_out_without_a_session_started() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"partial_transcript","text":"x"}"#,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let provider = provider(base).with_verify_timeout(Duration::from_millis(150));
    let started = Instant::now();
    let error = provider.verify_key(&options(), &key()).await.unwrap_err();
    assert!(matches!(error, ProviderError::Connect(_)), "{error:?}");
    assert!(
        error.to_string().contains("did not start a session"),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    server.abort();
}

// ---------------------------------------------------------------------------
// Seam: object-safe, fakeable live session above the wire types
// ---------------------------------------------------------------------------

struct FakeSession {
    events: VecDeque<TranscriptEvent>,
    sent: Vec<Vec<i16>>,
    keyterms: Vec<String>,
    stopped: bool,
    model: String,
}

impl LiveSession for FakeSession {
    fn send_audio<'a>(
        &'a mut self,
        samples: &'a [i16],
    ) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            self.sent.push(samples.to_vec());
            Ok(())
        })
    }

    fn commit<'a>(&'a mut self) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move { Ok(()) })
    }

    fn update_keyterms<'a>(
        &'a mut self,
        keyterms: &'a [String],
    ) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            self.keyterms = keyterms.to_vec();
            Ok(())
        })
    }

    fn next_event<'a>(
        &'a mut self,
    ) -> ProviderFuture<'a, Result<Option<TranscriptEvent>, ProviderError>> {
        Box::pin(async move { Ok(self.events.pop_front()) })
    }

    fn stop_and_drain<'a>(&'a mut self) -> ProviderFuture<'a, Result<Vec<String>, ProviderError>> {
        Box::pin(async move {
            self.stopped = true;
            Ok(vec!["son".to_string()])
        })
    }

    fn close<'a>(&'a mut self) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            self.stopped = true;
        })
    }

    fn model(&self) -> &str {
        &self.model
    }
}

#[tokio::test]
async fn the_seam_is_object_safe_and_fakeable() {
    let mut session: Box<dyn LiveSession> = Box::new(FakeSession {
        events: VecDeque::from([
            TranscriptEvent::SessionStarted {
                session_id: "fake".to_string(),
            },
            TranscriptEvent::Partial("mer".to_string()),
            TranscriptEvent::Committed("merhaba".to_string()),
        ]),
        sent: Vec::new(),
        keyterms: Vec::new(),
        stopped: false,
        model: "fake-model".to_string(),
    });
    assert_eq!(session.model(), "fake-model");
    assert!(matches!(
        session.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    assert_eq!(
        session.next_event().await.unwrap(),
        Some(TranscriptEvent::Partial("mer".to_string()))
    );
    assert_eq!(
        session.next_event().await.unwrap(),
        Some(TranscriptEvent::Committed("merhaba".to_string()))
    );
    session.send_audio(&[1, 2, 3]).await.unwrap();
    session.commit().await.unwrap();
    session
        .update_keyterms(&["Warp".to_string(), "Scribe".to_string()])
        .await
        .unwrap();
    assert_eq!(session.stop_and_drain().await.unwrap(), vec!["son"]);
    session.close().await;
    assert_eq!(session.next_event().await.unwrap(), None);
}

#[tokio::test]
async fn the_scribe_provider_satisfies_the_boxed_seam_with_context() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = ws_base(&listener).await;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"session_started","session_id":"s-seam"}"#,
            ))
            .await
            .unwrap();
        socket
            .send(Message::text(
                r#"{"message_type":"partial_transcript","text":"mer"}"#,
            ))
            .await
            .unwrap();
        let first = socket.next().await.unwrap().unwrap();
        let first: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
        assert_eq!(first["previous_text"], "önceki metin");
        let _ = socket.next().await;
    });

    let provider: Box<dyn TranscriptionProvider> =
        Box::new(ScribeProvider::new().with_realtime_url(base));
    fn accepts(_provider: &dyn TranscriptionProvider) {}
    accepts(provider.as_ref());
    let mut session = provider
        .connect_live(&options(), Some(&key()), Some("önceki metin".to_string()))
        .await
        .unwrap();
    assert_eq!(session.model(), "scribe_v3_live");
    assert!(matches!(
        session.next_event().await.unwrap(),
        Some(TranscriptEvent::SessionStarted { .. })
    ));
    assert_eq!(
        session.next_event().await.unwrap(),
        Some(TranscriptEvent::Partial("mer".to_string()))
    );
    session.send_audio(&[1, 2]).await.unwrap();
    session.close().await;
    server.await.unwrap();

    // The batch options translation is part of the same seam.
    let batch = BatchOptions::from_settings(&Settings::default());
    assert_eq!(batch.language, None);
    assert!(batch.no_verbatim);
    assert_eq!(batch.numbers_format, Some("digits"));
}
