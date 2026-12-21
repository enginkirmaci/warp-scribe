//! The local Whisper provider and its live session.
//!
//! One std worker thread owns the loaded whisper.cpp engine; the session's
//! `send_audio` runs the pure segmentation gate and keeps at most one pending
//! preview (newer previews replace older ones). Final segments ride a small
//! bounded channel (backpressure) and always run before a pending preview.
//! Finals emit `TranscriptEvent::Committed`; previews emit
//! `TranscriptEvent::Partial` and never enter the transcript. `stop_and_drain`
//! flushes the remaining buffer when it passes the speech gate, drains every
//! queued final and returns only the not-yet-emitted committed segments.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use async_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};

use crate::audio::parse_wav;
use crate::key::ApiKey;
use crate::provider::{
    BatchError, BatchOptions, BatchTranscript, LiveOptions, LiveSession, ProviderError,
    ProviderFuture, TranscriptEvent, TranscriptionProvider, VerifiedKey,
};
use crate::whisper::config::{WhisperConfig, WhisperDevice};
use crate::whisper::engine::{LocalEngine, ModelCache, TranscribeRequest, samples_to_f32};
use crate::whisper::model::{ModelPin, WhisperModel, verify_model};
use crate::whisper::state::{LiveAction, LiveGate, build_prompt, context_words};

/// How many final segments may wait for the worker before `send_audio`
/// applies backpressure.
const FINAL_QUEUE_CAPACITY: usize = 8;
/// Preview decoding beam (finals use the configured beam, default 5).
const PREVIEW_BEAM: i32 = 1;
/// The default final decoding beam (the config default).
#[cfg(test)]
const FINAL_BEAM: i32 = 5;
/// The last committed context words included in the Whisper prompt.
const CONTEXT_WORDS: usize = 30;
/// The synthetic live session id; no network session exists.
const SESSION_ID: &str = "whisper-medium-local";

/// Loads a verified model into an engine. Production uses
/// [`WhisperEngine::load`]; tests inject a scripted engine behind a pin.
pub type EngineLoader =
    Arc<dyn Fn(&Path, WhisperDevice) -> Result<Box<dyn LocalEngine>, String> + Send + Sync>;

/// The local Whisper provider over the shared provider seam.
#[derive(Clone)]
pub struct WhisperProvider {
    models_dir: PathBuf,
    loader: EngineLoader,
    /// The next take's tunables; updated while idle through
    /// `TranscriptionProvider::set_whisper_config`.
    config: Arc<Mutex<WhisperConfig>>,
    /// A test-supplied pin that overrides the configured model pin.
    pin_override: Option<ModelPin>,
}

impl std::fmt::Debug for WhisperProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WhisperProvider")
            .field("models_dir", &self.models_dir)
            .field("config", &self.config())
            .finish_non_exhaustive()
    }
}

impl WhisperProvider {
    /// The production provider for `~/.warp/scribe/models`; the selected
    /// model and tuneables come from the settings applied to it before a take.
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        let cache = Arc::new(ModelCache::new());
        let loader: EngineLoader = Arc::new(move |path, device| cache.load_engine(path, device));
        Self {
            models_dir: models_dir.into(),
            loader,
            config: Arc::new(Mutex::new(WhisperConfig::default())),
            pin_override: None,
        }
    }

    /// Build a provider with an explicit pin and engine loader (tests and
    /// local HTTP model servers). The pinned file must still verify.
    pub fn with_pin_and_loader(
        models_dir: impl Into<PathBuf>,
        pin: ModelPin,
        loader: EngineLoader,
    ) -> Self {
        Self {
            models_dir: models_dir.into(),
            loader,
            config: Arc::new(Mutex::new(WhisperConfig::default())),
            pin_override: Some(pin),
        }
    }

    /// Build a provider with the production pin and an injected loader.
    pub fn with_loader(models_dir: impl Into<PathBuf>, loader: EngineLoader) -> Self {
        Self {
            models_dir: models_dir.into(),
            loader,
            config: Arc::new(Mutex::new(WhisperConfig::default())),
            pin_override: None,
        }
    }

    /// Use an explicit thread budget (tests pin it; production uses
    /// the `whisper_threads` setting).
    pub fn with_threads(self, threads: usize) -> Self {
        {
            let mut config = self
                .config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            config.threads = Some(threads.clamp(1, crate::whisper::MAX_MODEL_THREADS));
        }
        self
    }

    /// Use an explicit model/thread/beam/device config (tests or a host that
    /// does not apply settings through the provider seam).
    pub fn with_config(self, config: WhisperConfig) -> Self {
        {
            *self
                .config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
        }
        self
    }

    /// Apply the next take's config to this provider.
    pub fn set_config(&self, config: WhisperConfig) {
        *self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
    }

    /// The current config snapshot.
    pub fn config(&self) -> WhisperConfig {
        *self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The model directory this provider reads.
    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    /// The model pin this provider currently verifies.
    pub fn pin(&self) -> ModelPin {
        self.pin_override
            .clone()
            .unwrap_or_else(|| self.config().model.pin())
    }

    /// The selected model.
    pub fn model(&self) -> WhisperModel {
        self.config().model
    }

    /// True when the selected model file exists and passes its size/checksum
    /// check.
    pub fn model_ready(&self) -> bool {
        verify_model(&self.models_dir, &self.pin()).is_ok()
    }

    fn load_engine(&self) -> Result<Box<dyn LocalEngine>, String> {
        let config = self.config();
        let pin = self.pin();
        let path = verify_model(&self.models_dir, &pin).map_err(|reason| {
            tracing::warn!("local Whisper model is not ready: {reason}");
            model_not_ready_sentence(config.model, &reason)
        })?;
        (self.loader)(&path, config.device)
    }
}

/// The user sentence when a local take cannot start because the model is
/// absent or not the pinned file for the selected model.
pub fn model_not_ready_sentence(model: WhisperModel, reason: &str) -> String {
    format!(
        "the {} model is not ready ({reason}); download it in Warp Scribe Settings → Dictation, or run `warp-scribe-cli doctor` to check the model file",
        model.display_name()
    )
}

enum WorkerEvent {
    Partial(String),
    Committed(String),
    Failed(ProviderError),
    Drained,
}

struct FinalJob {
    audio: Vec<i16>,
}

struct PreviewJob {
    audio: Vec<i16>,
}

#[derive(Clone)]
struct WorkerConfig {
    language: Option<String>,
    keyterms: Vec<String>,
    threads: usize,
    beam: i32,
    adaptive_audio_ctx: bool,
}

struct Worker {
    engine: Box<dyn LocalEngine>,
    config: Arc<Mutex<WorkerConfig>>,
    context: VecDeque<String>,
    finals: Receiver<FinalJob>,
    pending_preview: Arc<Mutex<Option<PreviewJob>>>,
    wake: Receiver<()>,
    output: Sender<WorkerEvent>,
    stop: Arc<AtomicBool>,
}

impl Worker {
    fn run(mut self) {
        loop {
            match self.finals.try_recv() {
                Ok(job) => {
                    if self.run_final(job).is_err() {
                        break;
                    }
                    continue;
                }
                Err(TryRecvError::Closed) if !self.stop.load(Ordering::SeqCst) => {
                    // The session dropped without a stop; there is nothing
                    // more to transcribe.
                    break;
                }
                Err(_) => {}
            }
            if self.stop.load(Ordering::SeqCst) {
                *self
                    .pending_preview
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                let _ = self.output.send_blocking(WorkerEvent::Drained);
                break;
            }
            let preview = self
                .pending_preview
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(preview) = preview {
                self.run_preview(preview);
                continue;
            }
            match self.wake.recv_blocking() {
                Ok(()) => {}
                Err(_) => break,
            }
        }
    }

    fn prompt_and_settings(&self) -> (String, Option<String>, usize, i32, bool) {
        let config = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let context: Vec<String> = self.context.iter().cloned().collect();
        (
            build_prompt(&config.keyterms, &context),
            config.language,
            config.threads,
            config.beam,
            config.adaptive_audio_ctx,
        )
    }

    fn run_final(&mut self, job: FinalJob) -> Result<(), ()> {
        let (prompt, language, threads, beam, adaptive_audio_ctx) = self.prompt_and_settings();
        let audio = samples_to_f32(&job.audio);
        let audio_seconds = job.audio.len() as f64 / 16_000.0;
        let mut request = TranscribeRequest::new(language, beam, threads)
            .with_adaptive_audio_ctx(adaptive_audio_ctx);
        request.prompt = prompt;
        let started = Instant::now();
        let result = self.engine.transcribe(&audio, &request);
        match result {
            Ok(text) => {
                tracing::info!(
                    "local Whisper final: {:.2}s audio in {:.2}s (beam {beam}, {threads} threads)",
                    audio_seconds,
                    started.elapsed().as_secs_f64()
                );
                let text = text.trim().to_string();
                if !text.is_empty() {
                    let words = context_words(&text, CONTEXT_WORDS);
                    self.context.extend(words);
                    while self.context.len() > CONTEXT_WORDS {
                        self.context.pop_front();
                    }
                    if self
                        .output
                        .send_blocking(WorkerEvent::Committed(text))
                        .is_err()
                    {
                        return Err(());
                    }
                }
                Ok(())
            }
            Err(message) => {
                tracing::warn!(
                    "local Whisper final failed: {:.2}s audio after {:.2}s: {message}",
                    audio_seconds,
                    started.elapsed().as_secs_f64()
                );
                let _ = self
                    .output
                    .send_blocking(WorkerEvent::Failed(ProviderError::Local(message)));
                Err(())
            }
        }
    }

    fn run_preview(&mut self, job: PreviewJob) {
        if self.stop.load(Ordering::SeqCst) {
            return;
        }
        let (prompt, language, threads, _beam, adaptive_audio_ctx) = self.prompt_and_settings();
        let audio = samples_to_f32(&job.audio);
        let audio_seconds = job.audio.len() as f64 / 16_000.0;
        let mut request = TranscribeRequest::new(language, PREVIEW_BEAM, threads)
            .with_adaptive_audio_ctx(adaptive_audio_ctx);
        request.prompt = prompt;
        // A preview failure never fails the take; it only means the overlay
        // keeps the previous hypothesis until the next preview or final.
        let started = Instant::now();
        match self.engine.transcribe(&audio, &request) {
            Ok(text) => {
                tracing::debug!(
                    "local Whisper preview: {:.2}s audio in {:.2}s (beam {PREVIEW_BEAM}, {threads} threads)",
                    audio_seconds,
                    started.elapsed().as_secs_f64()
                );
                let text = text.trim().to_string();
                if !text.is_empty() {
                    let _ = self.output.send_blocking(WorkerEvent::Partial(text));
                }
            }
            Err(message) => {
                tracing::warn!(
                    "local Whisper preview failed: {:.2}s audio after {:.2}s: {message}",
                    audio_seconds,
                    started.elapsed().as_secs_f64()
                );
            }
        }
    }
}

/// One live local session: audio gate in, normalized events out.
pub struct WhisperLiveSession {
    gate: LiveGate,
    finals_tx: Sender<FinalJob>,
    pending_preview: Arc<Mutex<Option<PreviewJob>>>,
    wake_tx: Sender<()>,
    output_rx: Receiver<WorkerEvent>,
    config: Arc<Mutex<WorkerConfig>>,
    stop: Arc<AtomicBool>,
    model_id: String,
    started_sent: bool,
    closed: bool,
}

impl WhisperLiveSession {
    fn start(
        engine: Box<dyn LocalEngine>,
        language: Option<String>,
        keyterms: Vec<String>,
        config: WhisperConfig,
    ) -> Self {
        let (finals_tx, finals_rx) = bounded::<FinalJob>(FINAL_QUEUE_CAPACITY);
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (output_tx, output_rx) = unbounded::<WorkerEvent>();
        let pending_preview: Arc<Mutex<Option<PreviewJob>>> = Arc::new(Mutex::new(None));
        let model_id = config.model.model_id().to_string();
        let worker_config = Arc::new(Mutex::new(WorkerConfig {
            language,
            keyterms,
            threads: config.resolved_threads(),
            beam: i32::from(config.beam),
            adaptive_audio_ctx: config.adaptive_audio_ctx,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            engine,
            config: Arc::clone(&worker_config),
            context: VecDeque::new(),
            finals: finals_rx,
            pending_preview: Arc::clone(&pending_preview),
            wake: wake_rx,
            output: output_tx,
            stop: Arc::clone(&stop),
        };
        if let Err(error) = thread::Builder::new()
            .name("warp-scribe-whisper".to_string())
            .spawn(move || worker.run())
        {
            tracing::error!("could not spawn the local Whisper worker thread: {error}");
        }
        Self {
            gate: LiveGate::new(),
            finals_tx,
            pending_preview,
            wake_tx,
            output_rx,
            config: worker_config,
            stop,
            model_id,
            started_sent: false,
            closed: false,
        }
    }

    fn clear_pending_preview(&self) {
        *self
            .pending_preview
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    fn wake(&self) {
        let _ = self.wake_tx.try_send(());
    }
}

impl LiveSession for WhisperLiveSession {
    fn send_audio<'a>(
        &'a mut self,
        samples: &'a [i16],
    ) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            if self.closed {
                return Err(ProviderError::Local(
                    "the local dictation session is closed".to_string(),
                ));
            }
            for action in self.gate.push(samples) {
                match action {
                    LiveAction::Preview(audio) => {
                        *self
                            .pending_preview
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some(PreviewJob { audio });
                        self.wake();
                    }
                    LiveAction::Final(audio) => {
                        // A final supersedes any preview of the same segment
                        // so a stale partial cannot arrive after it.
                        self.clear_pending_preview();
                        self.finals_tx.send(FinalJob { audio }).await.map_err(|_| {
                            ProviderError::Local(
                                "the local Whisper worker stopped unexpectedly".to_string(),
                            )
                        })?;
                        self.wake();
                    }
                }
            }
            Ok(())
        })
    }

    fn commit<'a>(&'a mut self) -> ProviderFuture<'a, Result<(), ProviderError>> {
        // The local engine's finals are driven by the silence/length gate and
        // the explicit `stop_and_drain` flush; a manual commit has no wire
        // request to send.
        Box::pin(async move { Ok(()) })
    }

    fn update_keyterms<'a>(
        &'a mut self,
        keyterms: &'a [String],
    ) -> ProviderFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            self.config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .keyterms = keyterms.to_vec();
            Ok(())
        })
    }

    fn next_event<'a>(
        &'a mut self,
    ) -> ProviderFuture<'a, Result<Option<TranscriptEvent>, ProviderError>> {
        Box::pin(async move {
            if !self.started_sent {
                self.started_sent = true;
                return Ok(Some(TranscriptEvent::SessionStarted {
                    session_id: SESSION_ID.to_string(),
                }));
            }
            match self.output_rx.recv().await {
                Ok(WorkerEvent::Partial(text)) => Ok(Some(TranscriptEvent::Partial(text))),
                Ok(WorkerEvent::Committed(text)) => Ok(Some(TranscriptEvent::Committed(text))),
                Ok(WorkerEvent::Failed(error)) => Err(error),
                Ok(WorkerEvent::Drained) | Err(_) => Ok(None),
            }
        })
    }

    fn stop_and_drain<'a>(&'a mut self) -> ProviderFuture<'a, Result<Vec<String>, ProviderError>> {
        Box::pin(async move {
            if self.closed {
                return Ok(Vec::new());
            }
            self.clear_pending_preview();
            if let Some(tail) = self.gate.flush() {
                self.finals_tx
                    .send(FinalJob { audio: tail })
                    .await
                    .map_err(|_| {
                        ProviderError::Local(
                            "the local Whisper worker stopped unexpectedly".to_string(),
                        )
                    })?;
            }
            self.stop.store(true, Ordering::SeqCst);
            self.wake();
            let mut tail = Vec::new();
            loop {
                match self.output_rx.recv().await {
                    Ok(WorkerEvent::Committed(text)) => {
                        let text = text.trim();
                        if !text.is_empty() {
                            tail.push(text.to_string());
                        }
                    }
                    Ok(WorkerEvent::Partial(_)) => {}
                    Ok(WorkerEvent::Failed(error)) => {
                        self.closed = true;
                        return Err(error);
                    }
                    Ok(WorkerEvent::Drained) => break,
                    Err(_) => break,
                }
            }
            self.closed = true;
            Ok(tail)
        })
    }

    fn close<'a>(&'a mut self) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            if self.closed {
                return;
            }
            self.closed = true;
            self.stop.store(true, Ordering::SeqCst);
            self.clear_pending_preview();
            self.wake();
        })
    }

    fn model(&self) -> &str {
        &self.model_id
    }
}

impl Drop for WhisperLiveSession {
    fn drop(&mut self) {
        // An aborted finalisation drops the live session while the worker may
        // still be finishing an inference. Signal it to exit as soon as that
        // call returns and discard any queued preview instead of leaving the
        // thread parked on its wake channel.
        self.stop.store(true, Ordering::SeqCst);
        self.clear_pending_preview();
        let _ = self.wake_tx.try_send(());
    }
}

impl TranscriptionProvider for WhisperProvider {
    fn connect_live<'a>(
        &'a self,
        options: &'a LiveOptions,
        _key: Option<&'a ApiKey>,
        _previous_text: Option<String>,
    ) -> ProviderFuture<'a, Result<Box<dyn LiveSession>, ProviderError>> {
        let provider = self.clone();
        let language = options.language.clone();
        let keyterms = options.keyterms.clone();
        Box::pin(async move {
            let config = provider.config();
            let engine = tokio::task::spawn_blocking(move || provider.load_engine())
                .await
                .map_err(|error| {
                    ProviderError::Local(format!(
                        "the local Whisper model load task failed: {error}"
                    ))
                })?
                .map_err(ProviderError::Local)?;
            Ok(Box::new(WhisperLiveSession::start(
                engine, language, keyterms, config,
            )) as Box<dyn LiveSession>)
        })
    }

    fn transcribe_batch<'a>(
        &'a self,
        file_name: &'a str,
        wav: &'a [u8],
        _key: Option<&'a ApiKey>,
        options: &'a BatchOptions,
    ) -> ProviderFuture<'a, Result<BatchTranscript, BatchError>> {
        self.transcribe_batch_owned(file_name.to_string(), wav.to_vec(), options.clone())
    }

    fn verify_key<'a>(
        &'a self,
        _options: &'a LiveOptions,
        _key: Option<&'a ApiKey>,
    ) -> ProviderFuture<'a, Result<VerifiedKey, ProviderError>> {
        Box::pin(async move {
            Err(ProviderError::Local(
                "API key verification is an ElevenLabs cloud check; the local Whisper engine needs no key"
                    .to_string(),
            ))
        })
    }
}

impl WhisperProvider {
    /// Batch-transcribe an owned WAV/options pair. Used by the engine
    /// dispatcher when it overrides the language for a local request or a
    /// retry fallback, so the returned future owns its inputs.
    pub(crate) fn transcribe_batch_owned(
        &self,
        _file_name: String,
        wav: Vec<u8>,
        options: BatchOptions,
    ) -> ProviderFuture<'static, Result<BatchTranscript, BatchError>> {
        let provider = self.clone();
        let language = options.language.clone();
        let keyterms = options.keyterms.clone();
        Box::pin(async move {
            let config = provider.config();
            let threads = config.resolved_threads();
            let model_id = config.model.model_id().to_string();
            let audio = parse_wav(&wav).map_err(|error| {
                BatchError::Local(format!(
                    "cannot read the WAV for local transcription: {error}"
                ))
            })?;
            let mut engine = tokio::task::spawn_blocking(move || provider.load_engine())
                .await
                .map_err(|error| {
                    BatchError::Local(format!("the local Whisper model load task failed: {error}"))
                })?
                .map_err(BatchError::Local)?;
            let samples = audio.samples;
            let text = tokio::task::spawn_blocking(move || {
                let mut request = TranscribeRequest::new(language, i32::from(config.beam), threads)
                    .with_adaptive_audio_ctx(config.adaptive_audio_ctx);
                request.prompt = build_prompt(&keyterms, &[]);
                let audio = samples_to_f32(&samples);
                engine.transcribe(&audio, &request)
            })
            .await
            .map_err(|error| {
                BatchError::Local(format!(
                    "the local Whisper transcription task failed: {error}"
                ))
            })?
            .map_err(BatchError::Local)?;
            Ok(BatchTranscript {
                text: text.trim().to_string(),
                model: model_id,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whisper::MODEL_ID;
    use std::time::{Duration, Instant};

    /// A scripted engine: returns "preview <n>" / "final <n>" based on beam
    /// size and records every request.
    struct ScriptedEngine {
        calls: Arc<Mutex<Vec<(i32, String, Option<String>, usize, bool)>>>,
        fail: bool,
    }

    impl LocalEngine for ScriptedEngine {
        fn transcribe(
            &mut self,
            audio: &[f32],
            request: &TranscribeRequest,
        ) -> Result<String, String> {
            assert!(!audio.is_empty());
            let mut calls = self.calls.lock().unwrap();
            calls.push((
                request.beam_size,
                request.prompt.clone(),
                request.language.clone(),
                request.threads,
                request.adaptive_audio_ctx,
            ));
            if self.fail {
                return Err("the local Whisper engine could not transcribe the audio".to_string());
            }
            let n = calls.len();
            Ok(if request.beam_size == PREVIEW_BEAM {
                format!("preview {n}")
            } else {
                format!("final {n}")
            })
        }
    }

    struct TestProvider {
        provider: WhisperProvider,
        _dir: tempfile::TempDir,
    }

    impl TestProvider {
        fn new(
            fail: bool,
            calls: Arc<Mutex<Vec<(i32, String, Option<String>, usize, bool)>>>,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let payload = b"abc";
            std::fs::write(dir.path().join("tiny.bin"), payload).unwrap();
            let pin = ModelPin {
                url: "http://127.0.0.1/model".to_string(),
                file_name: "tiny.bin".to_string(),
                size: payload.len() as u64,
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                    .to_string(),
            };
            let loader: EngineLoader = Arc::new(move |_, _| {
                Ok(Box::new(ScriptedEngine {
                    calls: Arc::clone(&calls),
                    fail,
                }) as Box<dyn LocalEngine>)
            });
            Self {
                provider: WhisperProvider::with_pin_and_loader(dir.path(), pin, loader)
                    .with_threads(2),
                _dir: dir,
            }
        }
    }

    fn tone(frames: usize, amplitude: f32) -> Vec<i16> {
        let samples = frames * 1600;
        (0..samples)
            .map(|index| {
                let phase = (index as f32) * 220.0 * 2.0 * std::f32::consts::PI / 16000.0;
                (phase.sin() * amplitude * 32767.0) as i16
            })
            .collect()
    }

    async fn wait_started(session: &mut dyn LiveSession) {
        loop {
            match session.next_event().await.unwrap() {
                Some(TranscriptEvent::SessionStarted { .. }) => return,
                Some(_) => {}
                None => panic!("session closed before starting"),
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_live_session_needs_no_key_and_commits_finals_in_order() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(false, Arc::clone(&calls));
        let options = LiveOptions {
            language: None,
            keyterms: vec!["ElevenLabs".to_string()],
            ..LiveOptions::default()
        };
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        assert_eq!(session.model(), MODEL_ID);

        session.send_audio(&tone(10, 0.2)).await.unwrap();
        session.send_audio(&tone(6, 0.0)).await.unwrap();
        let tail = session.stop_and_drain().await.unwrap();
        // The final segment triggered by silence may already be delivered via
        // next_event or returned from stop_and_drain; collect both in order.
        let mut committed = Vec::new();
        while let Ok(Some(event)) = session.next_event().await {
            if let TranscriptEvent::Committed(text) = event {
                committed.push(text);
            }
        }
        committed.extend(tail);
        assert_eq!(committed.len(), 1);
        assert!(committed[0].starts_with("final "));
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0].0, FINAL_BEAM);
        assert!(calls[0].1.contains("ElevenLabs"));
        assert_eq!(calls[0].2, None);
        session.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn previews_are_partials_and_coalesce_to_one_pending_request() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(false, Arc::clone(&calls));
        let options = LiveOptions::default();
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        // 15 seconds of speech: previews at 5, 10 and 15 s; the worker is fast
        // so some previews may coalesce.
        session.send_audio(&tone(150, 0.2)).await.unwrap();
        let mut partials = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(100), session.next_event()).await {
                Ok(Ok(Some(TranscriptEvent::Partial(text)))) => partials.push(text),
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) => break,
                Ok(Err(error)) => panic!("{error}"),
                Err(_) => {
                    if partials.len() >= 1 {
                        break;
                    }
                }
            }
        }
        assert!(!partials.is_empty(), "at least one preview is emitted");
        assert!(partials.iter().all(|text| text.starts_with("preview ")));
        let preview_calls = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(beam, _, _, _, _)| *beam == PREVIEW_BEAM)
            .count();
        assert!(
            preview_calls <= 3,
            "pending previews coalesce: {preview_calls}"
        );
        session.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stop_and_drain_flushes_a_tail_and_discards_short_audio() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(false, Arc::clone(&calls));
        let options = LiveOptions::default();
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        session.send_audio(&tone(5, 0.2)).await.unwrap();
        let tail = session.stop_and_drain().await.unwrap();
        assert_eq!(tail.len(), 1, "0.5 s of speech flushes one final");
        session.close().await;

        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(false, Arc::clone(&calls));
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        session.send_audio(&tone(3, 0.2)).await.unwrap();
        let tail = session.stop_and_drain().await.unwrap();
        assert!(tail.is_empty(), "under 0.5 s is not flushed");
        session.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn live_keyterms_update_the_next_prompt() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(false, Arc::clone(&calls));
        let options = LiveOptions::default();
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        session
            .update_keyterms(&["Warp".to_string(), "Scribe".to_string()])
            .await
            .unwrap();
        session.send_audio(&tone(5, 0.2)).await.unwrap();
        let _ = session.stop_and_drain().await.unwrap();
        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|(_, prompt, _, _, _)| prompt.contains("Warp Scribe"))
        );
        session.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_final_engine_failure_surfaces_as_a_provider_error() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(true, Arc::clone(&calls));
        let options = LiveOptions::default();
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        session.send_audio(&tone(10, 0.2)).await.unwrap();
        session.send_audio(&tone(6, 0.0)).await.unwrap();
        let result = session.stop_and_drain().await;
        assert!(matches!(result, Err(ProviderError::Local(_))), "{result:?}");
        session.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_model_fails_connect_with_a_clear_sentence_and_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let pin = ModelPin {
            url: "http://127.0.0.1/model".to_string(),
            file_name: "tiny.bin".to_string(),
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string(),
        };
        let loader: EngineLoader =
            Arc::new(|_, _| Err("the loader must not run without a verified model".to_string()));
        let provider = WhisperProvider::with_pin_and_loader(dir.path(), pin, loader);
        let error = provider
            .connect_live(&LiveOptions::default(), None, None)
            .await
            .err()
            .expect("missing model is an error");
        let message = error.to_string();
        assert!(
            message.contains("Whisper Medium q8_0 model is not ready"),
            "{message}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn batch_path_uses_final_beam_and_keyterms_without_a_key() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let dir = tempfile::tempdir().unwrap();
        let payload = b"abc";
        let pin = ModelPin {
            url: "http://127.0.0.1/model".to_string(),
            file_name: "tiny.bin".to_string(),
            size: payload.len() as u64,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string(),
        };
        std::fs::write(dir.path().join("tiny.bin"), payload).unwrap();
        let engine_calls = Arc::clone(&calls);
        let loader: EngineLoader = Arc::new(move |_, _| {
            Ok(Box::new(ScriptedEngine {
                calls: Arc::clone(&engine_calls),
                fail: false,
            }) as Box<dyn LocalEngine>)
        });
        let provider =
            WhisperProvider::with_pin_and_loader(dir.path(), pin, loader).with_threads(2);
        let wav = wav_bytes(&tone(5, 0.2));
        let options = BatchOptions {
            language: Some("tr".to_string()),
            keyterms: vec!["GitHub".to_string()],
            engine: crate::settings::Engine::Whisper,
            ..BatchOptions::default()
        };
        let transcript = provider
            .transcribe_batch("take.wav", &wav, None, &options)
            .await
            .unwrap();
        assert_eq!(transcript.model, MODEL_ID);
        assert!(transcript.text.starts_with("final "));
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0].0, FINAL_BEAM);
        assert!(calls[0].1.contains("GitHub"));
        assert_eq!(calls[0].2.as_deref(), Some("tr"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn configured_beam_threads_adaptive_window_and_model_apply_to_live_and_batch() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let test = TestProvider::new(false, Arc::clone(&calls));
        let mut config = WhisperConfig::default();
        config.model = WhisperModel::SmallQ8_0;
        config.threads = Some(7);
        config.beam = 2;
        config.adaptive_audio_ctx = true;
        test.provider.set_config(config);

        let options = LiveOptions::default();
        let mut session = test
            .provider
            .connect_live(&options, None, None)
            .await
            .unwrap();
        wait_started(session.as_mut()).await;
        assert_eq!(session.model(), "whisper-small");
        session.send_audio(&tone(10, 0.2)).await.unwrap();
        session.send_audio(&tone(6, 0.0)).await.unwrap();
        let _ = session.stop_and_drain().await.unwrap();
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, 2, "configured final beam");
            assert_eq!(calls[0].3, 7, "configured thread count");
            assert!(calls[0].4, "adaptive encoder window enabled");
        }
        session.close().await;

        let wav = wav_bytes(&tone(5, 0.2));
        let options = BatchOptions {
            language: Some("tr".to_string()),
            engine: crate::settings::Engine::Whisper,
            ..BatchOptions::default()
        };
        let transcript = test
            .provider
            .transcribe_batch("take.wav", &wav, None, &options)
            .await
            .unwrap();
        assert_eq!(transcript.model, "whisper-small");
        let calls = calls.lock().unwrap();
        let batch = calls.last().expect("batch call recorded");
        assert_eq!(batch.0, 2);
        assert_eq!(batch.3, 7);
        assert!(batch.4);
    }

    fn wav_bytes(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&32000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }
}
