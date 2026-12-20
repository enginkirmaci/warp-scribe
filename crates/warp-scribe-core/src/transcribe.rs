//! File transcription through the Scribe provider seam (T33).
//!
//! `warp-scribe-cli transcribe --file <wav>` reuses the same provider seam as
//! live dictation: batch mode posts the original WAV bytes, realtime mode
//! streams 100 ms PCM16 chunks with the chosen pace. Nothing here opens the
//! microphone, starts the app or touches its door; the only network use is the
//! provider call when a key and a valid WAV are present.
//!
//! Every failure stays inside a [`Transcription`] so `--json` remains valid
//! JSON even when setup fails before the request starts. The key and the
//! transcript never enter an error sentence, and events are written through
//! the caller's `events` writer (stdout for text mode, stderr when `--json`).

use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::audio::{CHUNK_DURATION, CHUNK_SAMPLES};
use crate::key::ApiKey;
use crate::paths::Paths;
use crate::provider::{
    LiveOptions, ProviderError, RealtimeTranscript, TranscriptEvent, TranscriptionProvider,
};
use crate::settings::Engine;
use crate::settings::Settings;

pub use crate::audio::{WavAudio, WavError, WavFile, parse_wav, read_wav};
pub use crate::provider::{
    BATCH_FALLBACK_MODEL, BATCH_MODEL, BatchError, BatchOptions, BatchTranscript, Pace,
};

/// The `warp-scribe-cli transcribe` command line.
pub const USAGE: &str = "\
Usage: warp-scribe-cli transcribe --file <wav> [--mode batch|realtime] [--json] [--events] [--pace realtime|none]

Transcribe a 16 kHz mono 16-bit WAV with the selected dictation engine:
ElevenLabs Scribe (cloud, needs an API key) or the local Whisper Medium model
(no key, no network). Standalone: no app or door is needed.

  --file <wav>       the recording to transcribe (required)
  --mode <mode>      batch or realtime (default); local realtime uses the
                     live silence/preview gate over the WAV
  --json             print {text, segments, model, duration_s, error?}
  --events           print partial/committed events as they arrive;
                     goes to stderr when --json is set
  --pace <pace>      realtime sends 100 ms chunks at real-time pace (default);
                     none sends as fast as possible";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    Batch,
    #[default]
    Realtime,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Batch => "batch",
            Self::Realtime => "realtime",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub file: PathBuf,
    pub mode: Mode,
    pub json: bool,
    pub events: bool,
    pub pace: Pace,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UsageError {
    #[error("--file <wav> is required")]
    MissingFile,
    #[error("`{0}` needs a value")]
    MissingValue(String),
    #[error("unexpected argument `{0}`")]
    Unexpected(String),
    #[error("--mode must be `batch` or `realtime`, not `{0}`")]
    InvalidMode(String),
    #[error("--pace must be `realtime` or `none`, not `{0}`")]
    InvalidPace(String),
}

/// Parse the arguments after `transcribe`. Manual parsing keeps the CLI free
/// of a framework for five flags and preserves the old `--flag=value` forms.
pub fn parse_args(args: Vec<String>) -> Result<Options, UsageError> {
    let mut options = Options {
        file: PathBuf::new(),
        mode: Mode::Realtime,
        json: false,
        events: false,
        pace: Pace::Realtime,
    };
    let mut file = None;
    let mut iter = args.into_iter();

    while let Some(argument) = iter.next() {
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_string(), Some(value.to_string()))
            }
            _ => (argument, None),
        };
        match flag.as_str() {
            "--file" => file = Some(PathBuf::from(take_value(&flag, inline, &mut iter)?)),
            "--mode" => {
                let value = take_value(&flag, inline, &mut iter)?;
                options.mode = match value.as_str() {
                    "batch" => Mode::Batch,
                    "realtime" => Mode::Realtime,
                    _ => return Err(UsageError::InvalidMode(value)),
                };
            }
            "--pace" => {
                let value = take_value(&flag, inline, &mut iter)?;
                options.pace = match value.as_str() {
                    "realtime" => Pace::Realtime,
                    "none" => Pace::None,
                    _ => return Err(UsageError::InvalidPace(value)),
                };
            }
            "--json" if inline.is_none() => options.json = true,
            "--events" if inline.is_none() => options.events = true,
            other => return Err(UsageError::Unexpected(other.to_string())),
        }
    }

    options.file = file.ok_or(UsageError::MissingFile)?;
    Ok(options)
}

fn take_value(
    flag: &str,
    inline: Option<String>,
    iter: &mut impl Iterator<Item = String>,
) -> Result<String, UsageError> {
    let value = inline
        .or_else(|| iter.next())
        .filter(|value| !value.is_empty() && !value.starts_with("--"))
        .ok_or_else(|| UsageError::MissingValue(flag.to_string()))?;
    Ok(value)
}

/// One realtime event, formatted for the `--events` stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventRecord {
    Partial(String),
    Committed(String),
    Error(String),
}

impl EventRecord {
    /// One line, safe for a terminal: event text never carries a newline.
    pub fn line(&self) -> String {
        match self {
            Self::Partial(text) => format!("partial: {}", one_line(text)),
            Self::Committed(text) => format!("committed: {}", one_line(text)),
            Self::Error(message) => format!("error: {}", one_line(message)),
        }
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The committed segments in order, joined for the plain and JSON `text`.
pub fn join_segments(segments: &[String]) -> String {
    segments.join(" ")
}

/// The stable `--json` shape. `error` is present only on failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcription {
    pub text: String,
    pub segments: Vec<String>,
    pub model: String,
    pub duration_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Transcription {
    /// Compact JSON (the shape the old CLI printed with `--json`).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            "{\"text\":\"\",\"segments\":[],\"model\":\"\",\"duration_s\":0.0,\
             \"error\":\"cannot encode the result\"}"
                .to_string()
        })
    }

    pub fn failed(&self) -> bool {
        self.error.is_some()
    }
}

/// The result of one transcription run; `success` mirrors `output.error`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub output: Transcription,
    pub success: bool,
}

/// The model named in the result when the request cannot start: the batch
/// model for batch mode, otherwise the configured realtime model.
pub fn requested_model(options: &Options, settings: &Settings) -> String {
    if settings.engine == Engine::Whisper {
        return crate::whisper::MODEL_ID.to_string();
    }
    match options.mode {
        Mode::Batch => BATCH_MODEL.to_string(),
        Mode::Realtime => settings.model.clone(),
    }
}

/// Build a failure result with empty text/segments and one error sentence.
pub fn failure(model: String, duration_s: f64, error: String) -> RunResult {
    RunResult {
        success: false,
        output: Transcription {
            text: String::new(),
            segments: Vec::new(),
            model,
            duration_s,
            error: Some(error),
        },
    }
}

/// Run one transcription with an explicit provider and settings, returning a
/// result whose output is always serializable. `events` receives partial /
/// committed lines only when [`Options::events`] is true; an error event is
/// emitted for a failed realtime run.
pub async fn run(
    options: &Options,
    settings: &Settings,
    paths: &Paths,
    key: Option<&ApiKey>,
    provider: &dyn TranscriptionProvider,
    events: &mut dyn Write,
) -> RunResult {
    let model = requested_model(options, settings);
    provider.set_whisper_language(Some(settings.whisper_language.clone()));
    let wav = match read_wav(&options.file) {
        Ok(wav) => wav,
        Err(error) => return failure(model, 0.0, error.to_string()),
    };
    let duration_s = wav.audio.duration_s();

    // The cloud path still reports a missing key before any provider/session
    // (and before any realtime event); the local engine needs no key.
    if settings.engine == Engine::ElevenLabs && key.is_none() {
        let message = format!(
            "no ElevenLabs API key; run `warp-scribe-cli config check`; store one in {} (0600) or set ELEVENLABS_API_KEY",
            paths.key_file.display()
        );
        return failure(model, duration_s, message);
    }

    match options.mode {
        Mode::Batch => {
            let file_name = options
                .file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "audio.wav".to_string());
            let batch_options = BatchOptions::from_settings(settings);
            match provider
                .transcribe_batch(&file_name, &wav.bytes, key, &batch_options)
                .await
            {
                Ok(batch) => success_batch(batch, duration_s),
                Err(error) => failure(model, duration_s, error.to_string()),
            }
        }
        Mode::Realtime => {
            let live_options = LiveOptions::from_settings(settings);
            let result = transcribe_realtime(
                provider,
                &live_options,
                key,
                &wav.audio,
                options.pace,
                options.events,
                events,
            )
            .await;
            match result {
                Ok(realtime) => {
                    let text = join_segments(&realtime.segments);
                    RunResult {
                        success: true,
                        output: Transcription {
                            text,
                            segments: realtime.segments,
                            model: realtime.model,
                            duration_s,
                            error: None,
                        },
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    if options.events {
                        let _ = writeln!(events, "{}", EventRecord::Error(message.clone()).line());
                    }
                    failure(model, duration_s, message)
                }
            }
        }
    }
}

fn success_batch(batch: BatchTranscript, duration_s: f64) -> RunResult {
    let segments = if batch.text.is_empty() {
        Vec::new()
    } else {
        vec![batch.text.clone()]
    };
    RunResult {
        success: true,
        output: Transcription {
            text: batch.text,
            segments,
            model: batch.model,
            duration_s,
            error: None,
        },
    }
}

/// Run the async checks on a private current-thread runtime. The CLI uses this
/// so the binary does not need to depend on the async runtime directly.
pub fn run_blocking(
    options: &Options,
    settings: &Settings,
    paths: &Paths,
    key: Option<&ApiKey>,
    provider: &dyn TranscriptionProvider,
    events: &mut dyn Write,
) -> RunResult {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(run(options, settings, paths, key, provider, events)),
        Err(error) => failure(
            requested_model(options, settings),
            0.0,
            format!("cannot start the async runtime: {error}"),
        ),
    }
}

async fn transcribe_realtime(
    provider: &dyn TranscriptionProvider,
    options: &LiveOptions,
    key: Option<&ApiKey>,
    audio: &crate::audio::WavAudio,
    pace: Pace,
    emit_events: bool,
    events: &mut dyn Write,
) -> Result<RealtimeTranscript, ProviderError> {
    let mut session = provider.connect_live(options, key, None).await?;
    let mut segments: Vec<String> = Vec::new();
    let mut on_event = |event: TranscriptEvent| {
        if emit_events {
            let record = match event {
                TranscriptEvent::Partial(text) => EventRecord::Partial(text),
                TranscriptEvent::Committed(text) => EventRecord::Committed(text),
                TranscriptEvent::SessionStarted { .. } => return,
            };
            let _ = writeln!(events, "{}", record.line());
        }
    };

    let result: Result<RealtimeTranscript, ProviderError> = async {
        for (index, chunk) in audio.samples.chunks(CHUNK_SAMPLES).enumerate() {
            if index > 0 && pace == Pace::Realtime {
                wait_until(
                    session.as_mut(),
                    tokio::time::Instant::now() + CHUNK_DURATION,
                    &mut segments,
                    &mut on_event,
                )
                .await?;
            } else {
                drain_ready(session.as_mut(), &mut segments, &mut on_event).await?;
            }
            session.send_audio(chunk).await?;
        }
        let tail = session.stop_and_drain().await?;
        for text in tail {
            on_event(TranscriptEvent::Committed(text.clone()));
            push_segment(&mut segments, text);
        }
        let model = session.model().to_string();
        Ok(RealtimeTranscript { segments, model })
    }
    .await;

    session.close().await;
    result
}

async fn wait_until(
    session: &mut dyn crate::provider::LiveSession,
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
    session: &mut dyn crate::provider::LiveSession,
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
            _ = tokio::time::sleep(std::time::Duration::ZERO) => return Ok(()),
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
