//! The engine dispatcher and the local provider path: keyless local batch and
//! live sessions, retry-only local fallback, and standalone `transcribe` with
//! the local engine. A scripted engine behind a small pinned temp file is
//! used; no real Whisper model, microphone or network is touched.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warp_scribe_core::audio::{CHUNK_SAMPLES, SAMPLE_RATE};
use warp_scribe_core::paths::Paths;
use warp_scribe_core::provider::{
    BatchError, BatchOptions, EngineProvider, LiveOptions, ScribeProvider, TranscriptionProvider,
};
use warp_scribe_core::session::{Connector, RealtimeConnector};
use warp_scribe_core::settings::{Engine, Settings};
use warp_scribe_core::transcribe::{self, Mode, Options, Pace};
use warp_scribe_core::whisper::WhisperProvider;
use warp_scribe_core::whisper::engine::{LocalEngine, TranscribeRequest};
use warp_scribe_core::whisper::model::ModelPin;
use warp_scribe_core::whisper::provider::EngineLoader;

const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

struct Recorded {
    beam: i32,
    prompt: String,
    language: Option<String>,
}

struct ScriptedEngine {
    calls: Arc<Mutex<Vec<Recorded>>>,
    fail: bool,
    response: Arc<Mutex<VecDeque<Result<String, String>>>>,
}

impl LocalEngine for ScriptedEngine {
    fn transcribe(&mut self, audio: &[f32], request: &TranscribeRequest) -> Result<String, String> {
        assert!(!audio.is_empty());
        self.calls.lock().unwrap().push(Recorded {
            beam: request.beam_size,
            prompt: request.prompt.clone(),
            language: request.language.clone(),
        });
        if self.fail {
            return Err("the local Whisper engine could not transcribe the audio".to_string());
        }
        if let Some(response) = self.response.lock().unwrap().pop_front() {
            return response;
        }
        Ok(if request.beam_size == 1 {
            "partial local".to_string()
        } else {
            "local final text".to_string()
        })
    }
}

struct LocalFixture {
    provider: EngineProvider,
    _dir: tempfile::TempDir,
    calls: Arc<Mutex<Vec<Recorded>>>,
}

fn local_fixture(ready: bool, fail: bool) -> LocalFixture {
    let dir = tempfile::tempdir().unwrap();
    let payload = b"abc";
    if ready {
        std::fs::write(dir.path().join("tiny-model.bin"), payload).unwrap();
    }
    let pin = ModelPin {
        url: "http://127.0.0.1:1/unused".to_string(),
        file_name: "tiny-model.bin".to_string(),
        size: payload.len() as u64,
        sha256: ABC_SHA256.to_string(),
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let engine_calls = Arc::clone(&calls);
    let response = Arc::new(Mutex::new(VecDeque::new()));
    let engine_response = Arc::clone(&response);
    let loader: EngineLoader = Arc::new(move |_, _| {
        Ok(Box::new(ScriptedEngine {
            calls: Arc::clone(&engine_calls),
            fail,
            response: Arc::clone(&engine_response),
        }) as Box<dyn LocalEngine>)
    });
    let whisper = WhisperProvider::with_pin_and_loader(dir.path(), pin, loader).with_threads(4);
    let scribe =
        ScribeProvider::with_endpoints("ws://127.0.0.1:1/unused", "http://127.0.0.1:1/unused")
            .with_batch_timeout(Duration::from_millis(300));
    let provider = EngineProvider::with_providers(scribe, whisper);
    LocalFixture {
        provider,
        _dir: dir,
        calls,
    }
}

fn pcm(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

fn mono_wav(samples: &[i16]) -> Vec<u8> {
    let data = pcm(samples);
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

fn tone(frames: usize, amplitude: f32) -> Vec<i16> {
    let samples = frames * CHUNK_SAMPLES;
    (0..samples)
        .map(|index| {
            let phase = (index as f32) * 220.0 * 2.0 * std::f32::consts::PI / SAMPLE_RATE as f32;
            (phase.sin() * amplitude * 32767.0) as i16
        })
        .collect()
}

fn batch_options(engine: Engine, local_fallback: bool) -> BatchOptions {
    BatchOptions {
        language: Some("tr".to_string()),
        keyterms: vec!["GitHub".to_string()],
        no_verbatim: true,
        numbers_format: None,
        tag_audio_events: false,
        engine,
        local_fallback,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn local_engine_batch_needs_no_key() {
    let fixture = local_fixture(true, false);
    let wav = mono_wav(&tone(5, 0.2));
    let transcript = fixture
        .provider
        .transcribe_batch(
            "take.wav",
            &wav,
            None,
            &batch_options(Engine::Whisper, false),
        )
        .await
        .unwrap();
    assert_eq!(transcript.text, "local final text");
    assert_eq!(transcript.model, "whisper-medium");
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].beam, 5);
    assert!(calls[0].prompt.contains("GitHub"));
    assert_eq!(calls[0].language.as_deref(), Some("tr"));
}

#[tokio::test(flavor = "current_thread")]
async fn retry_fallback_uses_a_ready_local_model_without_a_cloud_key() {
    let fixture = local_fixture(true, false);
    let wav = mono_wav(&tone(5, 0.2));
    let transcript = fixture
        .provider
        .transcribe_batch(
            "take.wav",
            &wav,
            None,
            &batch_options(Engine::ElevenLabs, true),
        )
        .await
        .unwrap();
    assert_eq!(transcript.text, "local final text");
    assert_eq!(transcript.model, "whisper-medium");
}

#[tokio::test(flavor = "current_thread")]
async fn retry_fallback_uses_the_whisper_language_not_the_cloud_one() {
    let fixture = local_fixture(true, false);
    fixture
        .provider
        .set_whisper_language(Some("en".to_string()));
    let wav = mono_wav(&tone(5, 0.2));
    let settings = Settings {
        engine: Engine::ElevenLabs,
        language: "tr".to_string(),
        whisper_language: "en".to_string(),
        fallback_to_local: true,
        ..Settings::default()
    };
    let options = BatchOptions::for_retry(&settings);
    assert_eq!(
        options.language.as_deref(),
        Some("tr"),
        "the cloud attempt keeps the ElevenLabs language"
    );
    let transcript = fixture
        .provider
        .transcribe_batch("take.wav", &wav, None, &options)
        .await
        .unwrap();
    assert_eq!(transcript.model, "whisper-medium");
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].language.as_deref(),
        Some("en"),
        "the local retry uses the Whisper language"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn repeated_engine_switches_keep_local_live_and_batch_working() {
    let fixture = local_fixture(true, false);
    let cloud = Settings {
        language: "tr".to_string(),
        whisper_language: "en".to_string(),
        ..Settings::default()
    };
    let local = Settings {
        engine: Engine::Whisper,
        ..cloud.clone()
    };
    let mut connector =
        RealtimeConnector::from_settings_with_provider(&cloud, fixture.provider.clone(), None);
    for _ in 0..4 {
        connector.apply_settings(&local);
        connector.apply_settings(&cloud);
    }
    connector.apply_settings(&local);
    assert_eq!(connector.options().engine, Engine::Whisper);
    assert_eq!(connector.options().language.as_deref(), Some("en"));

    let mut session = connector
        .connect()
        .await
        .expect("local live connect works after repeated switches");
    assert_eq!(session.model(), "whisper-medium");
    let audio = tone(5, 0.2);
    session.send_audio(&audio).await.unwrap();
    let _ = session.stop_and_drain().await.unwrap();
    session.close().await;

    let wav = mono_wav(&tone(5, 0.2));
    let transcript = connector
        .transcribe_batch("take.wav", &wav)
        .await
        .expect("local batch works after repeated switches");
    assert_eq!(transcript.model, "whisper-medium");
    assert_eq!(transcript.text, "local final text");
    let calls = fixture.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .all(|call| call.language.as_deref() == Some("en")),
        "all local requests use the Whisper language: {:?}",
        calls
            .iter()
            .map(|call| call.language.as_deref())
            .collect::<Vec<_>>()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn retry_fallback_without_a_verified_model_keeps_the_cloud_path() {
    let fixture = local_fixture(false, false);
    let wav = mono_wav(&tone(5, 0.2));
    let error = fixture
        .provider
        .transcribe_batch(
            "take.wav",
            &wav,
            None,
            &batch_options(Engine::ElevenLabs, true),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BatchError::Connect(_)),
        "without a ready model the cloud path runs: {error:?}"
    );
    assert!(
        fixture.calls.lock().unwrap().is_empty(),
        "the local engine must not run without a verified model"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_local_retry_is_not_retried_on_the_cloud() {
    let fixture = local_fixture(true, true);
    let wav = mono_wav(&tone(5, 0.2));
    let error = fixture
        .provider
        .transcribe_batch(
            "take.wav",
            &wav,
            None,
            &batch_options(Engine::ElevenLabs, true),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BatchError::Local(_)),
        "a local failure is returned as-is: {error:?}"
    );
    assert_eq!(fixture.calls.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn local_retry_fallback_is_opt_in_only() {
    let fixture = local_fixture(true, false);
    let wav = mono_wav(&tone(5, 0.2));
    let error = fixture
        .provider
        .transcribe_batch(
            "take.wav",
            &wav,
            None,
            &batch_options(Engine::ElevenLabs, false),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BatchError::Connect(_)),
        "fallback_to_local defaults off: {error:?}"
    );
    assert!(fixture.calls.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn transcribe_uses_the_local_engine_for_batch_and_realtime_without_a_key() {
    let fixture = local_fixture(true, false);
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_home(dir.path());
    let wav_path = dir.path().join("take.wav");
    let mut samples = tone(10, 0.2);
    samples.extend(tone(6, 0.0));
    std::fs::write(&wav_path, mono_wav(&samples)).unwrap();
    let settings = Settings {
        engine: Engine::Whisper,
        language: "auto".to_string(),
        keyterms: vec!["Warp".to_string()],
        ..Settings::default()
    };

    for mode in [Mode::Batch, Mode::Realtime] {
        let options = Options {
            file: wav_path.clone(),
            mode,
            json: true,
            events: true,
            pace: Pace::None,
        };
        let mut events = Vec::new();
        let result = transcribe::run(
            &options,
            &settings,
            &paths,
            None,
            &fixture.provider,
            &mut events,
        )
        .await;
        assert!(result.success, "{:?}", result.output);
        assert!(result.output.error.is_none());
        assert_eq!(result.output.model, "whisper-medium");
        assert_eq!(result.output.text, "local final text");
        assert!(!result.output.text.contains("partial"));
    }

    let calls = fixture.calls.lock().unwrap();
    assert!(calls.iter().any(|call| call.beam == 5));
    assert!(
        calls.iter().all(|call| call.prompt.contains("Warp")),
        "the local prompt carries keyterms"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cloud_transcribe_still_reports_a_missing_key_before_connecting() {
    let fixture = local_fixture(true, false);
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_home(dir.path());
    let wav_path = dir.path().join("take.wav");
    std::fs::write(&wav_path, mono_wav(&tone(2, 0.2))).unwrap();
    let options = Options {
        file: wav_path,
        mode: Mode::Realtime,
        json: true,
        events: true,
        pace: Pace::None,
    };
    let mut events = Vec::new();
    let result = transcribe::run(
        &options,
        &Settings::default(),
        &paths,
        None,
        &fixture.provider,
        &mut events,
    )
    .await;
    assert!(!result.success);
    let error = result.output.error.unwrap_or_default();
    assert!(error.contains("no ElevenLabs API key"), "{error}");
    assert!(
        events.is_empty(),
        "no realtime events before a session exists"
    );
    assert!(fixture.calls.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn local_live_connect_ignores_a_key_and_reports_the_local_model() {
    let fixture = local_fixture(true, false);
    let mut options = LiveOptions::default();
    options.engine = Engine::Whisper;
    let mut session = fixture
        .provider
        .connect_live(&options, None, None)
        .await
        .unwrap();
    assert_eq!(session.model(), "whisper-medium");
    session.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn session_connector_for_the_local_engine_is_keyless_for_live_and_retry() {
    let fixture = local_fixture(true, false);
    let settings = Settings {
        engine: Engine::Whisper,
        keyterms: vec!["Warp".to_string()],
        ..Settings::default()
    };
    let options = LiveOptions::from_settings(&settings);
    assert_eq!(options.engine, Engine::Whisper);
    // The cloud wire model stays configured for cloud key checks; the local
    // session reports its own `whisper-medium` model.
    assert_eq!(options.model, "scribe_v3_live");
    let mut connector = RealtimeConnector::new(Arc::new(fixture.provider.clone()), options, None);
    let mut session = connector
        .connect()
        .await
        .expect("local connect needs no key");
    assert_eq!(session.model(), "whisper-medium");
    session.close().await;

    let wav = mono_wav(&tone(5, 0.2));
    let transcript = connector
        .transcribe_batch("take.wav", &wav)
        .await
        .expect("local retry/batch needs no key");
    assert_eq!(transcript.model, "whisper-medium");
    assert_eq!(transcript.text, "local final text");
}
