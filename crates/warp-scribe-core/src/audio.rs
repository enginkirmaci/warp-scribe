//! Linux audio capture behind a platform seam and the realtime chunk stream.
//!
//! `pw-record` is a child process so a wedged PipeWire graph cannot wedge the
//! dictation core; the raw 16 kHz mono s16le stream is cut into 100 ms chunks
//! for the realtime provider and handed to the spool in the same pass.
//!
//! Capture is behind [`SoundSource`] and [`CaptureBackend`] so tests use a
//! deterministic [`ScriptedSource`] or a fake executable and a future Windows
//! WASAPI backend implements the same seam without touching the session. No
//! test opens a real microphone.
//!
//! This module also holds the 16 kHz mono 16-bit WAV reader/validator used by
//! the batch file and retry paths. Ported from omarchy-scribe's `audio.rs` and
//! `transcribe.rs` (MIT; see NOTICE).

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const CHUNK_SAMPLES: usize = 1_600;
pub const CHUNK_BYTES: usize = CHUNK_SAMPLES * 2;
/// One realtime chunk is 100 ms of 16 kHz mono s16 PCM.
pub const CHUNK_DURATION: Duration = Duration::from_millis(100);
/// The old 2-second pre-roll window, in chunks. The session owns the buffer;
/// this constant keeps capture, tests and the session agreeing on its size.
pub const PRE_ROLL_CHUNKS: usize = 20;
/// The bounded stop grace before the child is killed.
pub const STOP_GRACE: Duration = Duration::from_millis(300);

/// `pw-record` 1.6 rejects the short aliases; keep the long forms exactly.
pub const PW_RECORD_ARGS: [&str; 10] = [
    "--rate",
    "16000",
    "--channels",
    "1",
    "--raw",
    "--format",
    "s16",
    "--latency",
    "20ms",
    "-",
];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AudioError {
    #[error("pw-record not found")]
    Missing,
    #[error("pw-record failed: {0}")]
    Exited(String),
    #[error("audio read failed: {0}")]
    Io(String),
    #[error("audio capture is not available on this platform")]
    UnsupportedPlatform,
}

/// The boxed future an object-safe async source method returns.
pub type AudioFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A chunk source: the production `pw-record` child, a Windows WASAPI source
/// later, or a deterministic fake in tests.
pub trait SoundSource: Send {
    /// The next 100 ms chunk, or `None` once the source has ended.
    fn next_chunk<'a>(&'a mut self) -> AudioFuture<'a, Result<Option<Vec<i16>>, AudioError>>;
    /// Stop capture. Bounded for the production source.
    fn stop<'a>(&'a mut self) -> AudioFuture<'a, ()>;
}

/// A capture backend. Linux's production backend spawns `pw-record`; a
/// future Windows WASAPI backend implements this same trait and is selected
/// in [`open_capture`] alone.
pub trait CaptureBackend: Send + Sync {
    fn open(&self, max_session: Option<Duration>) -> Result<Box<dyn SoundSource>, AudioError>;
}

/// A deterministic source for tests: chunks are served in order and `stop`
/// makes the source yield `None`.
#[derive(Default)]
pub struct ScriptedSource {
    chunks: VecDeque<Vec<i16>>,
    stopped: bool,
}

impl ScriptedSource {
    pub fn new(chunks: impl IntoIterator<Item = Vec<i16>>) -> Self {
        Self {
            chunks: chunks.into_iter().collect(),
            stopped: false,
        }
    }

    /// Chunks not yet served.
    pub fn remaining(&self) -> usize {
        self.chunks.len()
    }
}

impl SoundSource for ScriptedSource {
    fn next_chunk<'a>(&'a mut self) -> AudioFuture<'a, Result<Option<Vec<i16>>, AudioError>> {
        Box::pin(async move {
            if self.stopped {
                return Ok(None);
            }
            Ok(self.chunks.pop_front())
        })
    }

    fn stop<'a>(&'a mut self) -> AudioFuture<'a, ()> {
        Box::pin(async move {
            self.stopped = true;
        })
    }
}

/// A bounded ring of captured chunks for the two-second pre-roll (and the
/// reconnect gap replay): the session pushes every captured chunk and flushes
/// what it holds once the provider session is live. `Default` holds
/// [`PRE_ROLL_CHUNKS`] chunks, i.e. two seconds of 100 ms audio.
#[derive(Debug, Clone, Default)]
pub struct PreRoll {
    chunks: VecDeque<Vec<i16>>,
    capacity: usize,
}

impl PreRoll {
    /// A two-second pre-roll buffer.
    pub fn new() -> Self {
        Self::with_capacity(PRE_ROLL_CHUNKS)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            capacity,
        }
    }

    /// Add the next chunk, dropping the oldest once the window is full.
    pub fn push(&mut self, chunk: Vec<i16>) {
        if self.capacity == 0 {
            return;
        }
        self.chunks.push_back(chunk);
        while self.chunks.len() > self.capacity {
            self.chunks.pop_front();
        }
    }

    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub fn chunks(&self) -> impl Iterator<Item = &Vec<i16>> {
        self.chunks.iter()
    }

    pub fn into_chunks(self) -> Vec<Vec<i16>> {
        self.chunks.into()
    }

    pub fn total_samples(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum()
    }
}

/// The production `pw-record` source.
pub struct PwRecord {
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    buffer: Vec<u8>,
    started: Instant,
    max_session: Option<Duration>,
    finished: bool,
    stopped: bool,
}

impl PwRecord {
    pub fn spawn(max_session: Option<Duration>) -> Result<Self, AudioError> {
        Self::from_command(pw_record_command(), max_session)
    }

    /// Start a capture from any command that writes raw s16le to stdout. The
    /// tests use a shell script; production uses [`PwRecord::spawn`].
    pub fn from_command(
        mut command: Command,
        max_session: Option<Duration>,
    ) -> Result<Self, AudioError> {
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                AudioError::Missing
            } else {
                AudioError::Io(error.to_string())
            }
        })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AudioError::Io("pw-record has no stdout".to_string()))?;
        Ok(Self {
            child: Some(child),
            stdout: Some(stdout),
            buffer: Vec::with_capacity(CHUNK_BYTES * 2),
            started: Instant::now(),
            max_session,
            finished: false,
            stopped: false,
        })
    }

    async fn finish(&mut self) -> Result<(), AudioError> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let status = child
            .wait()
            .await
            .map_err(|error| AudioError::Io(error.to_string()))?;
        let mut stderr = String::new();
        if let Some(mut error_pipe) = child.stderr.take() {
            let _ = error_pipe.read_to_string(&mut stderr).await;
        }
        if !status.success() && !self.stopped {
            let line = stderr
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .map(clean_error_line)
                .filter(|line| !line.is_empty())
                .unwrap_or_else(|| "pw-record exited unexpectedly".to_string());
            return Err(AudioError::Exited(line));
        }
        Ok(())
    }

    /// The next 100 ms chunk, or `None` when the child ends, the session
    /// reaches its maximum length, or [`PwRecord::stop`] was called.
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<i16>>, AudioError> {
        if self.finished {
            return Ok(None);
        }
        if let Some(max) = self.max_session
            && self.started.elapsed() >= max
        {
            self.stop().await;
            return Ok(None);
        }

        loop {
            if self.buffer.len() >= CHUNK_BYTES {
                let chunk: Vec<u8> = self.buffer.drain(..CHUNK_BYTES).collect();
                return Ok(Some(samples(&chunk)));
            }

            let Some(stdout) = self.stdout.as_mut() else {
                self.finished = true;
                return Ok(None);
            };
            let mut bytes = [0u8; 8192];
            let read = match stdout.read(&mut bytes).await {
                Ok(read) => read,
                Err(error) => {
                    self.finished = true;
                    self.stop().await;
                    return Err(AudioError::Io(error.to_string()));
                }
            };

            if read == 0 {
                self.finished = true;
                self.stdout = None;
                self.finish().await?;
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.buffer);
                return Ok(Some(samples(&rest)));
            }
            self.buffer.extend_from_slice(&bytes[..read]);
        }
    }

    /// Stop the child: SIGINT, then SIGKILL after [`STOP_GRACE`]. The call is
    /// bounded even when the child ignores SIGINT.
    pub async fn stop(&mut self) {
        self.stopped = true;
        self.finished = true;
        self.stdout = None;
        let Some(mut child) = self.child.take() else {
            return;
        };
        #[cfg(unix)]
        signal(child.id(), libc::SIGINT);
        match tokio::time::timeout(STOP_GRACE, child.wait()).await {
            Ok(Ok(_)) => {}
            _ => {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }
}

impl SoundSource for PwRecord {
    fn next_chunk<'a>(&'a mut self) -> AudioFuture<'a, Result<Option<Vec<i16>>, AudioError>> {
        Box::pin(async move { PwRecord::next_chunk(self).await })
    }

    fn stop<'a>(&'a mut self) -> AudioFuture<'a, ()> {
        Box::pin(async move { PwRecord::stop(self).await })
    }
}

impl Drop for PwRecord {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        #[cfg(unix)]
        signal(child.id(), libc::SIGINT);
        let _ = child.start_kill();
    }
}

#[cfg(unix)]
fn signal(pid: Option<u32>, signal: libc::c_int) {
    if let Some(pid) = pid {
        // The child may already be gone; a failed kill is not an error here.
        unsafe {
            libc::kill(pid as libc::pid_t, signal);
        }
    }
}

/// The production `pw-record` command with the exact long options. Exposed so
/// the option test does not have to spawn a real microphone.
pub fn pw_record_command() -> Command {
    let mut command = Command::new("pw-record");
    command.args(PW_RECORD_ARGS);
    command
}

/// Linux's `pw-record` backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct PwRecordBackend;

impl CaptureBackend for PwRecordBackend {
    fn open(&self, max_session: Option<Duration>) -> Result<Box<dyn SoundSource>, AudioError> {
        PwRecord::spawn(max_session).map(|source| Box::new(source) as Box<dyn SoundSource>)
    }
}

/// Open the production capture source for this platform. Linux uses the
/// `pw-record` backend; a future Windows WASAPI backend plugs in here and
/// implements [`CaptureBackend`].
pub fn open_capture(max_session: Option<Duration>) -> Result<Box<dyn SoundSource>, AudioError> {
    #[cfg(target_os = "linux")]
    {
        PwRecordBackend.open(max_session)
    }
    #[cfg(windows)]
    {
        crate::audio_windows::WasapiBackend.open(max_session)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = max_session;
        Err(AudioError::UnsupportedPlatform)
    }
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect()
}

/// Collapse an error-pipe line to one printable, bounded line. The capture
/// path never includes audio or transcript content in an error, only this
/// last stderr line of the capture helper.
fn clean_error_line(line: &str) -> String {
    let printable: String = line
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    const LIMIT: usize = 500;
    if collapsed.chars().count() <= LIMIT {
        return collapsed;
    }
    let mut truncated: String = collapsed.chars().take(LIMIT).collect();
    truncated.push('…');
    truncated
}

// ---------------------------------------------------------------------------
// WAV reading and validation (shared by the provider's batch/file paths)
// ---------------------------------------------------------------------------

/// Decoded 16 kHz mono 16-bit PCM audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavAudio {
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

impl WavAudio {
    pub fn duration_s(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.samples.len() as f64 / f64::from(self.sample_rate)
    }
}

/// A validated WAV file and its original bytes (for the multipart upload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavFile {
    pub bytes: Vec<u8>,
    pub audio: WavAudio,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WavError {
    #[error("cannot read {path}: {message}")]
    Read { path: String, message: String },
    #[error("not a WAV file (the RIFF/WAVE header is missing)")]
    NotWav,
    #[error("the WAV file is truncated")]
    Truncated,
    #[error("the WAV file has no fmt chunk")]
    MissingFormat,
    #[error("the WAV file has no data chunk")]
    MissingData,
    #[error("the WAV data chunk comes before the fmt chunk")]
    DataBeforeFormat,
    #[error("unsupported WAV encoding {encoding}; only 16-bit PCM is supported")]
    UnsupportedEncoding { encoding: u16 },
    #[error("unsupported WAV channel count {channels}; only mono is supported")]
    UnsupportedChannels { channels: u16 },
    #[error("unsupported WAV sample rate {rate} Hz; expected {SAMPLE_RATE} Hz")]
    UnsupportedSampleRate { rate: u32 },
    #[error("unsupported WAV bit depth {bits}; expected 16-bit")]
    UnsupportedBits { bits: u16 },
    #[error("the WAV fmt chunk is malformed")]
    MalformedFormat,
}

/// Read and validate a WAV file, keeping the original bytes for the multipart
/// upload in batch mode.
pub fn read_wav(path: &Path) -> Result<WavFile, WavError> {
    let bytes = std::fs::read(path).map_err(|error| WavError::Read {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    let audio = parse_wav(&bytes)?;
    Ok(WavFile { bytes, audio })
}

/// A small chunk-walking parser: only what Scribe needs, and a clear rejection
/// for every format the API does not accept.
pub fn parse_wav(bytes: &[u8]) -> Result<WavAudio, WavError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(WavError::NotWav);
    }

    let mut format: Option<WavFormat> = None;
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32_at(bytes, offset + 4) as usize;
        let body_start = offset + 8;
        if body_start > bytes.len() {
            return Err(WavError::Truncated);
        }

        match id {
            b"fmt " => {
                if size < 16 || body_start + 16 > bytes.len() {
                    return Err(WavError::Truncated);
                }
                format = Some(WavFormat {
                    encoding: u16_at(bytes, body_start),
                    channels: u16_at(bytes, body_start + 2),
                    sample_rate: u32_at(bytes, body_start + 4),
                    block_align: u16_at(bytes, body_start + 12),
                    bits: u16_at(bytes, body_start + 14),
                });
            }
            b"data" => {
                let Some(format) = format else {
                    return Err(WavError::DataBeforeFormat);
                };
                validate_format(&format)?;
                let available = bytes.len() - body_start;
                let length = size.min(available);
                if !length.is_multiple_of(2) {
                    return Err(WavError::Truncated);
                }
                let data = &bytes[body_start..body_start + length];
                let samples = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| i16::from_le_bytes(*pair))
                    .collect();
                return Ok(WavAudio {
                    sample_rate: format.sample_rate,
                    samples,
                });
            }
            _ => {}
        }

        offset = match body_start.checked_add(size).and_then(|end| {
            // RIFF chunks are word aligned; an odd payload has one pad byte.
            end.checked_add(size & 1)
        }) {
            Some(next) if next <= bytes.len() => next,
            _ => return Err(WavError::Truncated),
        };
    }

    if format.is_none() {
        return Err(WavError::MissingFormat);
    }
    Err(WavError::MissingData)
}

struct WavFormat {
    encoding: u16,
    channels: u16,
    sample_rate: u32,
    block_align: u16,
    bits: u16,
}

fn validate_format(format: &WavFormat) -> Result<(), WavError> {
    if format.encoding != 1 {
        return Err(WavError::UnsupportedEncoding {
            encoding: format.encoding,
        });
    }
    if format.channels != 1 {
        return Err(WavError::UnsupportedChannels {
            channels: format.channels,
        });
    }
    if format.sample_rate != SAMPLE_RATE {
        return Err(WavError::UnsupportedSampleRate {
            rate: format.sample_rate,
        });
    }
    if format.bits != 16 {
        return Err(WavError::UnsupportedBits { bits: format.bits });
    }
    if format.block_align != 2 {
        return Err(WavError::MalformedFormat);
    }
    Ok(())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}
