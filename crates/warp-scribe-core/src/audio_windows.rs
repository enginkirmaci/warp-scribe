//! Windows WASAPI capture backend (T42.3).
//!
//! [`WasapiSource`] opens the default console capture endpoint through the
//! real WASAPI COM interfaces on a dedicated worker thread and streams 100 ms
//! chunks of 16 kHz mono PCM16 to the session exactly like the Linux
//! `pw-record` source. The async runtime only awaits a bounded channel; it
//! never blocks on Core Audio.
//!
//! The device's shared-mode mix format (float32, int16, packed int24 or int32
//! PCM, any channel count and sample rate) is decoded, averaged down to mono
//! and band-limited resampled to 16 kHz by the pure [`PcmConverter`] and
//! [`CaptureStream`] types. No captured audio is ever logged, and error
//! messages carry only Win32 error text.
//!
//! Automated tests in this module use only the pure converter/stream code and
//! fake in-memory workers; none opens a microphone or plays audio.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOT_FOUND, HANDLE, RPC_E_CHANGED_MODE, WAIT_FAILED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_UNSUPPORTED_FORMAT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_NOPERSIST,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eCapture, eConsole,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{GUID, HRESULT, IUnknown, PCWSTR};

use crate::audio::{
    AudioError, AudioFuture, CHUNK_DURATION, CHUNK_SAMPLES, CaptureBackend, SAMPLE_RATE,
    STOP_GRACE, SoundSource,
};

/// Shared-mode capture buffer requested from the engine, in 100 ns units
/// (100 ms).
const CAPTURE_BUFFER_HNS: i64 = 100 * 10_000;
/// The worker wakes at least this often to re-check stop and the session
/// deadline, so cleanup stays bounded even if the engine stops signalling.
const EVENT_WAIT_MS: u32 = 20;
/// Queued 100 ms chunks allowed before the worker applies backpressure
/// (64 chunks = 6.4 s, far more than a healthy session ever buffers).
const EVENT_CAPACITY: usize = 64;
/// Backpressure retry interval; a blocked send still notices `stop`.
const SEND_RETRY: Duration = Duration::from_millis(2);
/// Retry interval while [`WasapiSource`] is being dropped.
const DROP_POLL: Duration = Duration::from_millis(1);

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM`; defined here so no extra windows crate feature
/// is needed beyond `Win32_Media_Audio`.
const SUBTYPE_PCM: GUID = GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

// ---------------------------------------------------------------------------
// Pure format description, decoder and resampler
// ---------------------------------------------------------------------------

/// Sample encoding of a WASAPI shared-mode mix format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmEncoding {
    /// 32-bit IEEE 754 float.
    Float32,
    /// Signed 16-bit little-endian integer.
    Int16,
    /// Signed 24-bit little-endian integer packed in three bytes.
    Int24,
    /// Signed 32-bit little-endian integer (also used for 24-in-32 containers,
    /// which are left-justified in the 32-bit word).
    Int32,
}

impl PcmEncoding {
    /// Container size of one sample in bytes.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Float32 | Self::Int32 => 4,
            Self::Int16 => 2,
            Self::Int24 => 3,
        }
    }
}

/// A validated interleaved input format that [`PcmConverter`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureFormat {
    sample_rate: u32,
    channels: u16,
    encoding: PcmEncoding,
}

impl CaptureFormat {
    /// Describe a mix format. Zero rates/channels and absurdly high rates are
    /// rejected with [`AudioError::Io`] instead of producing a runaway filter.
    pub fn new(sample_rate: u32, channels: u16, encoding: PcmEncoding) -> Result<Self, AudioError> {
        if sample_rate == 0 {
            return Err(unsupported_format("the sample rate is zero"));
        }
        if sample_rate > MAX_INPUT_RATE {
            return Err(unsupported_format(&format!(
                "the sample rate {sample_rate} Hz is outside the supported range"
            )));
        }
        if channels == 0 {
            return Err(unsupported_format("the channel count is zero"));
        }
        Ok(Self {
            sample_rate,
            channels,
            encoding,
        })
    }

    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub const fn channels(&self) -> u16 {
        self.channels
    }

    pub const fn encoding(&self) -> PcmEncoding {
        self.encoding
    }

    /// Bytes in one interleaved frame of all channels.
    pub fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * self.encoding.bytes_per_sample()
    }
}

/// Upper bound accepted for a device sample rate. Every real audio endpoint
/// (up to 1.536 MHz) fits; a corrupt driver value fails with a clear error.
const MAX_INPUT_RATE: u32 = 1_536_000;

/// Windowed-sinc radius in zero crossings of the (scaled) filter.
const SINC_ZERO_CROSSINGS: f64 = 8.0;
/// Stopband guard when downsampling: keep the cutoff slightly below the
/// output Nyquist so aliases fall into the window's stopband.
const DOWNSAMPLE_GUARD: f64 = 0.95;

/// Streaming band-limited resampler to 16 kHz.
///
/// Input positions are continuous across pushes; samples needed as lookahead
/// are retained, and already-consumed history is discarded. The kernel is a
/// Blackman-windowed sinc centred on each output position, so the filter has
/// zero phase delay at the mapped sample rate and a new stream emits its first
/// output once half the kernel width is available.
struct Resampler {
    /// Input samples per output sample (`input_rate / 16_000`).
    step: f64,
    /// Cutoff relative to the input Nyquist, `<= 1.0`.
    cutoff: f64,
    /// Half the kernel support measured in input samples.
    half_width: f64,
    /// Next output position relative to `input[0]`.
    position: f64,
    /// Retained mono input samples (never logged).
    input: Vec<f64>,
}

impl Resampler {
    fn new(input_rate: u32) -> Self {
        let ratio = f64::from(SAMPLE_RATE) / f64::from(input_rate);
        let cutoff = if ratio < 1.0 {
            ratio * DOWNSAMPLE_GUARD
        } else {
            1.0
        };
        Self {
            step: f64::from(input_rate) / f64::from(SAMPLE_RATE),
            cutoff,
            half_width: SINC_ZERO_CROSSINGS / cutoff,
            position: 0.0,
            input: Vec::new(),
        }
    }

    fn process(&mut self, mono: &[f64], output: &mut Vec<i16>) {
        self.input.extend_from_slice(mono);
        loop {
            // The furthest input index this output needs. Emit only once that
            // sample has arrived; indices before the start behave as silence.
            let last_needed = (self.position + self.half_width).floor();
            if last_needed >= self.input.len() as f64 {
                break;
            }
            let first = (self.position - self.half_width).ceil().max(0.0) as usize;
            let last = (last_needed.max(0.0) as usize).min(self.input.len() - 1);
            let mut sum = 0.0_f64;
            for (offset, &sample) in self.input[first..=last].iter().enumerate() {
                let distance = self.position - (first + offset) as f64;
                sum += sample * kernel(distance, self.half_width, self.cutoff);
            }
            output.push(pcm16(sum));
            self.position += self.step;
        }

        // Drop history no future output can touch. `ceil(position - half_width)`
        // is the first input index still inside any future kernel.
        let discard = (self.position - self.half_width).ceil().max(0.0);
        let discard = if discard >= self.input.len() as f64 {
            self.input.len()
        } else {
            discard as usize
        };
        if discard > 0 {
            self.input.drain(..discard);
            self.position -= discard as f64;
        }
    }
}

/// Blackman-windowed sinc kernel at `distance` input samples from the centre.
fn kernel(distance: f64, half_width: f64, cutoff: f64) -> f64 {
    let normalized = distance / half_width;
    if normalized <= -1.0 || normalized >= 1.0 {
        return 0.0;
    }
    let x = cutoff * distance;
    let sinc = if x.abs() < 1e-12 {
        1.0
    } else {
        let pi_x = std::f64::consts::PI * x;
        pi_x.sin() / pi_x
    };
    let pi_u = std::f64::consts::PI * normalized;
    let window = 0.42 + 0.5 * pi_u.cos() + 0.08 * (2.0 * pi_u).cos();
    cutoff * sinc * window
}

/// Round and saturate a normalized sample to signed 16-bit PCM.
fn pcm16(sample: f64) -> i16 {
    (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

/// Decode one interleaved little-endian sample to a normalized `f64`.
fn decode_sample(sample: &[u8], encoding: PcmEncoding) -> f64 {
    match encoding {
        PcmEncoding::Float32 => {
            let value = f64::from(f32::from_le_bytes([
                sample[0], sample[1], sample[2], sample[3],
            ]));
            if value.is_nan() {
                0.0
            } else {
                value.clamp(-1.0, 1.0)
            }
        }
        PcmEncoding::Int16 => f64::from(i16::from_le_bytes([sample[0], sample[1]])) / 32_768.0,
        PcmEncoding::Int24 => {
            let raw =
                i32::from(sample[0]) | (i32::from(sample[1]) << 8) | (i32::from(sample[2]) << 16);
            let signed = (raw << 8) >> 8;
            f64::from(signed) / 8_388_608.0
        }
        PcmEncoding::Int32 => {
            f64::from(i32::from_le_bytes([
                sample[0], sample[1], sample[2], sample[3],
            ])) / 2_147_483_648.0
        }
    }
}

/// Decode, downmix and resample interleaved device packets into 16 kHz mono
/// PCM16 samples, keeping lookahead/history across calls.
pub struct PcmConverter {
    format: CaptureFormat,
    resampler: Resampler,
    mono: Vec<f64>,
}

impl PcmConverter {
    /// Build a converter for a validated format (always 16 kHz output).
    pub fn new(format: CaptureFormat) -> Result<Self, AudioError> {
        // Re-validate so a format can never bypass the bounds through a
        // different constructor path.
        let format = CaptureFormat::new(format.sample_rate, format.channels, format.encoding)?;
        Ok(Self {
            format,
            resampler: Resampler::new(format.sample_rate),
            mono: Vec::new(),
        })
    }

    pub const fn format(&self) -> CaptureFormat {
        self.format
    }

    /// Convert one packet containing a whole number of interleaved frames.
    /// Returns every 16 kHz output sample that becomes available, which is
    /// normally zero or a handful per packet.
    pub fn convert(&mut self, interleaved: &[u8]) -> Result<Vec<i16>, AudioError> {
        if interleaved.is_empty() {
            return Ok(Vec::new());
        }
        let frame_bytes = self.format.frame_bytes();
        if !interleaved.len().is_multiple_of(frame_bytes) {
            return Err(AudioError::Io(
                "audio capture packet is not aligned to whole frames".to_string(),
            ));
        }
        let channels = usize::from(self.format.channels);
        let sample_bytes = self.format.encoding.bytes_per_sample();
        let frames = interleaved.len() / frame_bytes;
        self.mono.clear();
        self.mono.reserve(frames);
        for frame in interleaved.chunks_exact(frame_bytes) {
            let mut sum = 0.0_f64;
            for sample in frame.chunks_exact(sample_bytes) {
                sum += decode_sample(sample, self.format.encoding);
            }
            self.mono.push(sum / channels as f64);
        }
        let estimated =
            frames.saturating_mul(SAMPLE_RATE as usize) / self.format.sample_rate as usize + 2;
        let mut output = Vec::with_capacity(estimated);
        self.resampler.process(&self.mono, &mut output);
        Ok(output)
    }

    /// Convert `frames` of digital silence. Silent WASAPI packets still
    /// advance the stream clock and the resampler state.
    pub fn convert_silence(&mut self, frames: u32) -> Vec<i16> {
        if frames == 0 {
            return Vec::new();
        }
        let frames = frames as usize;
        self.mono.clear();
        self.mono.resize(frames, 0.0);
        let estimated =
            frames.saturating_mul(SAMPLE_RATE as usize) / self.format.sample_rate as usize + 2;
        let mut output = Vec::with_capacity(estimated);
        self.resampler.process(&self.mono, &mut output);
        output
    }
}

/// How many complete 100 ms chunks fit inside `max_session`.
///
/// The bound is an audio-duration cap: `None` is unlimited, `Some(250 ms)`
/// allows two chunks and `Some(99 ms)` allows none. Wall-clock expiry is
/// enforced separately by [`SessionLimit`].
fn max_chunks_for(max_session: Option<Duration>) -> Option<u64> {
    let max = max_session?;
    let chunk_nanos = CHUNK_DURATION.as_nanos();
    if chunk_nanos == 0 {
        return Some(u64::MAX);
    }
    let chunks = max.as_nanos() / chunk_nanos;
    Some(u64::try_from(chunks).unwrap_or(u64::MAX))
}

/// Pure wall-clock expiry state shared by the async source and its worker.
#[derive(Debug, Clone, Copy)]
struct SessionLimit {
    max_session: Option<Duration>,
}

impl SessionLimit {
    fn new(max_session: Option<Duration>) -> Self {
        Self { max_session }
    }

    fn expired(self, elapsed: Duration) -> bool {
        self.max_session.is_some_and(|max| elapsed >= max)
    }
}

/// Converts arbitrary device packets into complete 1600-sample chunks and
/// enforces the `max_session` audio-duration cap. State lives across packets;
/// a partial chunk is never emitted.
pub struct CaptureStream {
    converter: PcmConverter,
    pending: Vec<i16>,
    emitted_chunks: u64,
    max_chunks: Option<u64>,
}

impl CaptureStream {
    /// Build a chunk stream for `format` with an optional maximum session
    /// length. A session shorter than one 100 ms chunk yields no audio.
    pub fn new(format: CaptureFormat, max_session: Option<Duration>) -> Result<Self, AudioError> {
        Ok(Self {
            converter: PcmConverter::new(format)?,
            pending: Vec::with_capacity(CHUNK_SAMPLES),
            emitted_chunks: 0,
            max_chunks: max_chunks_for(max_session),
        })
    }

    /// True once the configured maximum number of chunks was emitted.
    pub fn is_finished(&self) -> bool {
        self.max_chunks
            .is_some_and(|max| self.emitted_chunks >= max)
    }

    /// Complete chunks emitted so far (each exactly [`CHUNK_SAMPLES`] long).
    pub fn emitted_chunks(&self) -> u64 {
        self.emitted_chunks
    }

    /// Feed one device packet and return any chunks it completed. Packets
    /// after the session cap are ignored without touching the converter.
    pub fn push_interleaved(&mut self, interleaved: &[u8]) -> Result<Vec<Vec<i16>>, AudioError> {
        if self.is_finished() {
            return Ok(Vec::new());
        }
        let samples = self.converter.convert(interleaved)?;
        let mut chunks = Vec::new();
        self.ingest(&samples, &mut chunks);
        Ok(chunks)
    }

    /// Feed `frames` of silence (a WASAPI silent packet).
    pub fn push_silence(&mut self, frames: u32) -> Vec<Vec<i16>> {
        if self.is_finished() {
            return Vec::new();
        }
        let samples = self.converter.convert_silence(frames);
        let mut chunks = Vec::new();
        self.ingest(&samples, &mut chunks);
        chunks
    }

    fn ingest(&mut self, samples: &[i16], chunks: &mut Vec<Vec<i16>>) {
        let mut rest = samples;
        while !rest.is_empty() && !self.is_finished() {
            let missing = CHUNK_SAMPLES - self.pending.len();
            let take = missing.min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == CHUNK_SAMPLES {
                let full = std::mem::replace(&mut self.pending, Vec::with_capacity(CHUNK_SAMPLES));
                chunks.push(full);
                self.emitted_chunks = self.emitted_chunks.saturating_add(1);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Mix-format parsing
// ---------------------------------------------------------------------------

fn unsupported_format(reason: &str) -> AudioError {
    AudioError::Io(format!("unsupported audio capture format: {reason}"))
}

fn pcm_encoding(bits: u16) -> Option<PcmEncoding> {
    match bits {
        16 => Some(PcmEncoding::Int16),
        24 => Some(PcmEncoding::Int24),
        32 => Some(PcmEncoding::Int32),
        _ => None,
    }
}

fn float_encoding(bits: u16) -> Option<PcmEncoding> {
    match bits {
        32 => Some(PcmEncoding::Float32),
        _ => None,
    }
}

/// Copy and validate a `WAVEFORMATEX` returned by `IAudioClient::GetMixFormat`.
///
/// # Safety
/// `pointer` must be null or point to a valid `WAVEFORMATEX` (and, for the
/// extensible tag, a `WAVEFORMATEXTENSIBLE` with at least 22 bytes of
/// extension) that stays alive for the duration of the call.
unsafe fn parse_mix_format(pointer: *const WAVEFORMATEX) -> Result<CaptureFormat, AudioError> {
    if pointer.is_null() {
        return Err(AudioError::Io(
            "the audio capture device returned no mix format".to_string(),
        ));
    }
    let base = unsafe { std::ptr::read_unaligned(pointer) };
    let tag = base.wFormatTag;
    let channels = base.nChannels;
    let sample_rate = base.nSamplesPerSec;
    let bits = base.wBitsPerSample;
    let block_align = base.nBlockAlign;
    let encoding = match tag {
        WAVE_FORMAT_PCM_TAG => pcm_encoding(bits),
        WAVE_FORMAT_IEEE_FLOAT_TAG => float_encoding(bits),
        WAVE_FORMAT_EXTENSIBLE_TAG => {
            if base.cbSize < 22 {
                return Err(unsupported_format("the extensible format is truncated"));
            }
            let extended =
                unsafe { std::ptr::read_unaligned(pointer.cast::<WAVEFORMATEXTENSIBLE>()) };
            // WAVEFORMATEXTENSIBLE is byte-packed; copy the GUID out without
            // forming an unaligned reference to the field.
            let subformat = unsafe { std::ptr::addr_of!(extended.SubFormat).read_unaligned() };
            if subformat == SUBTYPE_PCM {
                pcm_encoding(bits)
            } else if subformat == SUBTYPE_IEEE_FLOAT {
                float_encoding(bits)
            } else {
                return Err(unsupported_format("the subformat is not PCM or IEEE float"));
            }
        }
        other => {
            return Err(unsupported_format(&format!("format tag 0x{other:04x}")));
        }
    }
    .ok_or_else(|| unsupported_format(&format!("{bits}-bit samples in format tag 0x{tag:04x}")))?;

    let format = CaptureFormat::new(sample_rate, channels, encoding)?;
    if usize::from(block_align) != format.frame_bytes() {
        return Err(unsupported_format(&format!(
            "block alignment {block_align} does not match {} channels of {encoding:?}",
            format.channels
        )));
    }
    Ok(format)
}

// ---------------------------------------------------------------------------
// WASAPI worker
// ---------------------------------------------------------------------------

fn is_endpoint_not_found(code: HRESULT) -> bool {
    code == HRESULT::from_win32(ERROR_NOT_FOUND.0)
}

/// Turn a Win32/COM failure into a user-safe `AudioError::Io` sentence. Only
/// the context and the OS error text are included, never captured audio.
fn wasapi_error(context: &str, error: windows::core::Error) -> AudioError {
    let code = error.code();
    let detail = if code == AUDCLNT_E_DEVICE_INVALIDATED || code == AUDCLNT_E_RESOURCES_INVALIDATED
    {
        "the audio capture device was disconnected or invalidated".to_string()
    } else if code == AUDCLNT_E_UNSUPPORTED_FORMAT {
        "the audio capture device rejected the format as unsupported".to_string()
    } else if code == AUDCLNT_E_DEVICE_IN_USE {
        "the audio capture device is in use by another application".to_string()
    } else if code == AUDCLNT_E_SERVICE_NOT_RUNNING {
        "the Windows audio service is not running".to_string()
    } else {
        error.to_string()
    };
    AudioError::Io(format!("{context}: {detail}"))
}

/// Marks the calling thread as COM-initialized and balances with
/// `CoUninitialize` on drop when this call was the one that initialized COM.
struct ThreadCom {
    owned: bool,
}

impl ThreadCom {
    fn initialize_worker() -> Result<Self, AudioError> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Ok(Self { owned: true })
        } else {
            Err(wasapi_error(
                "cannot initialize COM for audio capture",
                windows::core::Error::from_hresult(result),
            ))
        }
    }

    fn initialize_probe() -> Option<Self> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Some(Self { owned: true })
        } else if result == RPC_E_CHANGED_MODE {
            // The thread already has COM in another apartment (for example an
            // STA UI thread); the enumerator can still be queried from it.
            Some(Self { owned: false })
        } else {
            None
        }
    }
}

impl Drop for ThreadCom {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Owned auto-reset Win32 event used for shared-mode event-driven capture.
struct AudioEvent {
    handle: HANDLE,
}

impl AudioEvent {
    fn create() -> Result<Self, AudioError> {
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|error| wasapi_error("cannot create the audio capture event", error))?;
        Ok(Self { handle })
    }

    fn raw(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for AudioEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Stops the shared-mode stream when the worker leaves its loop for any
/// reason (clean stop, deadline, device error or panic).
struct StartedCapture<'a> {
    client: &'a IAudioClient,
}

impl Drop for StartedCapture<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// One message from the capture worker to the async source.
enum CaptureEvent {
    Chunk(Vec<i16>),
    Failed(AudioError),
}

/// Queue an event with bounded waits. Returns `false` if the consumer is gone
/// or a stop was requested while the bounded queue was full.
fn send_event(
    sender: &mpsc::Sender<CaptureEvent>,
    mut event: CaptureEvent,
    stop: &AtomicBool,
) -> bool {
    loop {
        match sender.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::error::TrySendError::Full(returned)) => {
                if stop.load(Ordering::Acquire) {
                    return false;
                }
                event = returned;
                std::thread::sleep(SEND_RETRY);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
        }
    }
}

/// Thread entry point: run the blocking WASAPI capture and report a failure
/// unless the session asked to stop. Dropping `done` wakes a waiting `stop`.
fn run_worker(
    sender: mpsc::Sender<CaptureEvent>,
    stop: Arc<AtomicBool>,
    done: oneshot::Sender<()>,
    started: Instant,
    limit: SessionLimit,
) {
    if let Err(error) = capture_loop(&sender, &stop, started, limit)
        && !stop.load(Ordering::Acquire)
    {
        let _ = send_event(&sender, CaptureEvent::Failed(error), &stop);
    }
    drop(done);
}

/// Blocking WASAPI capture loop. Runs entirely on the dedicated worker thread
/// after COM is initialized as MTA; no async runtime thread ever calls COM.
fn capture_loop(
    sender: &mpsc::Sender<CaptureEvent>,
    stop: &AtomicBool,
    started: Instant,
    limit: SessionLimit,
) -> Result<(), AudioError> {
    if stop.load(Ordering::Acquire) || limit.expired(started.elapsed()) {
        return Ok(());
    }
    // A session shorter than one 100 ms chunk never needs to touch a device.
    if max_chunks_for(limit.max_session) == Some(0) {
        return Ok(());
    }

    let _com = ThreadCom::initialize_worker()?;

    // COM is initialized on this thread above. The enumerator returns the
    // user's default console capture endpoint (a microphone or virtual input).
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None::<&IUnknown>, CLSCTX_ALL) }.map_err(
            |error| wasapi_error("cannot create the Windows audio device enumerator", error),
        )?;
    let device =
        unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }.map_err(|error| {
            if is_endpoint_not_found(error.code()) {
                AudioError::Io("no audio capture device is available".to_string())
            } else {
                wasapi_error("cannot open the default audio capture device", error)
            }
        })?;
    let audio_client: IAudioClient = unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        .map_err(|error| {
        wasapi_error("cannot activate the default audio capture device", error)
    })?;
    let event = AudioEvent::create()?;

    // Use the endpoint's shared-mode mix format and convert it ourselves, so
    // every realistic float/int mix format reaches the tested pure converter.
    let mix_pointer = unsafe { audio_client.GetMixFormat() }
        .map_err(|error| wasapi_error("cannot read the audio capture mix format", error))?;
    if mix_pointer.is_null() {
        return Err(AudioError::Io(
            "the audio capture device returned no mix format".to_string(),
        ));
    }
    let format_result = unsafe { parse_mix_format(mix_pointer) };
    let initialize_result = if format_result.is_ok() {
        // 100 ms shared buffer, event-driven, no persisted audio session.
        // `mix_pointer` stays valid until the CoTaskMemFree below.
        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                CAPTURE_BUFFER_HNS,
                0,
                mix_pointer,
                None,
            )
        }
        .map_err(|error| wasapi_error("cannot initialize audio capture", error))
    } else {
        Ok(())
    };
    unsafe {
        CoTaskMemFree(Some(mix_pointer.cast::<c_void>() as *const c_void));
    }
    let format = format_result?;
    initialize_result?;

    unsafe { audio_client.SetEventHandle(event.raw()) }
        .map_err(|error| wasapi_error("cannot attach the audio capture event", error))?;
    let capture: IAudioCaptureClient = unsafe { audio_client.GetService() }
        .map_err(|error| wasapi_error("cannot access the audio capture client", error))?;
    unsafe { audio_client.Start() }
        .map_err(|error| wasapi_error("cannot start audio capture", error))?;
    let _started = StartedCapture {
        client: &audio_client,
    };

    let frame_bytes = format.frame_bytes();
    let mut stream = CaptureStream::new(format, limit.max_session)?;

    while !stop.load(Ordering::Acquire)
        && !limit.expired(started.elapsed())
        && !stream.is_finished()
    {
        // Event-driven wakeup with a bounded timeout so stop/deadline are seen
        // even if the device stops delivering packets.
        let wait = unsafe { WaitForSingleObject(event.raw(), EVENT_WAIT_MS) };
        if wait == WAIT_FAILED {
            return Err(wasapi_error(
                "cannot wait for audio capture data",
                windows::core::Error::from_thread(),
            ));
        }
        if wait != WAIT_OBJECT_0 && wait != WAIT_TIMEOUT {
            return Err(AudioError::Io(format!(
                "waiting for audio capture data failed with status {}",
                wait.0
            )));
        }

        // Drain every complete packet the engine has queued. On a timeout this
        // is normally a no-op; checking is harmless and robust to missed wakes.
        loop {
            if stop.load(Ordering::Acquire) || limit.expired(started.elapsed()) {
                return Ok(());
            }
            let next_packet = unsafe { capture.GetNextPacketSize() }.map_err(|error| {
                wasapi_error("cannot read the audio capture packet size", error)
            })?;
            if next_packet == 0 {
                break;
            }

            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
                .map_err(|error| wasapi_error("cannot access the captured audio packet", error))?;
            if frames == 0 {
                let _ = unsafe { capture.ReleaseBuffer(0) };
                break;
            }

            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let chunks_result = if silent {
                Ok(stream.push_silence(frames))
            } else if data.is_null() {
                Err(AudioError::Io(
                    "the audio capture packet had no sample data".to_string(),
                ))
            } else {
                let byte_len = (frames as usize).checked_mul(frame_bytes).ok_or_else(|| {
                    AudioError::Io("the audio capture packet is too large".to_string())
                })?;
                // SAFETY: WASAPI guarantees `frames * frame_bytes` readable
                // bytes at `data` until ReleaseBuffer; format validation and
                // Initialize used the same frame layout.
                let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                stream.push_interleaved(bytes)
            };
            // Always return the packet to the engine, even if conversion
            // rejected it, before propagating either failure.
            let release_result = unsafe { capture.ReleaseBuffer(frames) }
                .map_err(|error| wasapi_error("cannot release the captured audio packet", error));
            let chunks = chunks_result?;
            release_result?;

            for chunk in chunks {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                if !send_event(sender, CaptureEvent::Chunk(chunk), stop) {
                    return Ok(());
                }
            }
            if stream.is_finished() {
                return Ok(());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Public source, backend and read-only readiness probe
// ---------------------------------------------------------------------------

/// Production Windows capture source: a dedicated WASAPI worker thread plus a
/// bounded async channel of 100 ms 16 kHz mono PCM16 chunks.
///
/// Open with [`WasapiSource::open`]; use it directly or boxed through
/// [`WasapiBackend`]/[`crate::audio::open_capture`]. `stop` is bounded by
/// [`STOP_GRACE`] and idempotent; dropping the source signals the worker and
/// waits the same bounded interval without ever hanging.
pub struct WasapiSource {
    receiver: mpsc::Receiver<CaptureEvent>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    done: Option<oneshot::Receiver<()>>,
    started: Instant,
    limit: SessionLimit,
    finished: bool,
}

impl WasapiSource {
    /// Open the default console capture endpoint and begin producing chunks.
    ///
    /// The device is opened on the worker thread; [open](Self::open) itself
    /// only spawns that thread, so a missing device, unsupported mix format or
    /// COM failure is reported by the first [`next_chunk`](Self::next_chunk).
    /// `max_session` caps both the wall-clock session and the emitted
    /// complete 100 ms chunks.
    pub fn open(max_session: Option<Duration>) -> Result<Self, AudioError> {
        let (sender, receiver) = mpsc::channel(EVENT_CAPACITY);
        let (done_sender, done_receiver) = oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let started = Instant::now();
        let limit = SessionLimit::new(max_session);
        let worker = std::thread::Builder::new()
            .name("warp-scribe-wasapi".to_string())
            .spawn(move || run_worker(sender, worker_stop, done_sender, started, limit))
            .map_err(|error| {
                AudioError::Io(format!("cannot start the audio capture thread: {error}"))
            })?;
        Ok(Self {
            receiver,
            stop,
            worker: Some(worker),
            done: Some(done_receiver),
            started,
            limit,
            finished: false,
        })
    }

    fn expired(&self) -> bool {
        self.limit.expired(self.started.elapsed())
    }

    /// The next 100 ms chunk (1600 samples of 16 kHz mono PCM16), or `None`
    /// when the session reaches `max_session`, capture stops cleanly, or
    /// [`stop`](Self::stop) was called. Device and format failures surface as
    /// `Err(AudioError)`.
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<i16>>, AudioError> {
        if self.finished {
            return Ok(None);
        }
        if self.expired() {
            self.stop().await;
            return Ok(None);
        }
        match self.receiver.recv().await {
            Some(CaptureEvent::Chunk(chunk)) => {
                if self.expired() {
                    self.stop().await;
                    return Ok(None);
                }
                Ok(Some(chunk))
            }
            Some(CaptureEvent::Failed(error)) => {
                self.finished = true;
                self.join_worker_bounded().await;
                Err(error)
            }
            None => {
                self.finished = true;
                self.join_worker_bounded().await;
                Ok(None)
            }
        }
    }

    /// Stop capture and wait at most [`STOP_GRACE`] for the worker to exit.
    /// Calling it again, or after the source ended, is an immediate no-op.
    pub async fn stop(&mut self) {
        self.finished = true;
        self.stop.store(true, Ordering::Release);
        self.join_worker_bounded().await;
    }

    async fn join_worker_bounded(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = tokio::time::timeout(STOP_GRACE, done).await;
        }
        let finished = self.worker.as_ref().is_some_and(JoinHandle::is_finished);
        if finished {
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        } else {
            // Bounded cleanup: never block the async runtime on a wedged COM
            // call. The worker holds only its own COM objects and observes the
            // stop flag with short waits, so detaching still cleans it up.
            self.worker = None;
        }
    }
}

impl SoundSource for WasapiSource {
    fn next_chunk<'a>(&'a mut self) -> AudioFuture<'a, Result<Option<Vec<i16>>, AudioError>> {
        Box::pin(async move { WasapiSource::next_chunk(self).await })
    }

    fn stop<'a>(&'a mut self) -> AudioFuture<'a, ()> {
        Box::pin(async move { WasapiSource::stop(self).await })
    }
}

impl Drop for WasapiSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let Some(worker) = self.worker.take() else {
            return;
        };
        // Signal first, then wait at most STOP_GRACE for a clean join. If a
        // native call is wedged, detach instead of hanging the caller; the
        // worker exits as soon as that call returns because stop is set.
        let deadline = Instant::now() + STOP_GRACE;
        while !worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(DROP_POLL);
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
    }
}

/// Windows's capture backend. Implements [`CaptureBackend`] by opening a
/// [`WasapiSource`] on the default console capture endpoint.
#[derive(Debug, Default, Clone, Copy)]
pub struct WasapiBackend;

impl CaptureBackend for WasapiBackend {
    fn open(&self, max_session: Option<Duration>) -> Result<Box<dyn SoundSource>, AudioError> {
        WasapiSource::open(max_session).map(|source| Box::new(source) as Box<dyn SoundSource>)
    }
}

/// Result of the read-only Windows capture-device probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureReadiness {
    /// Windows currently reports an active default console capture endpoint.
    /// It may still be muted, blocked by microphone privacy or silent; this
    /// probe does not open an audio stream.
    Ready,
    /// No default capture endpoint is available (no microphone connected or
    /// none selected as the default input).
    NoDevice,
    /// The audio device enumerator could not be queried right now.
    Unavailable,
}

/// Best-effort, read-only readiness probe for onboarding and diagnostics.
///
/// Enumerates the default capture endpoint through COM without activating an
/// audio client or opening a stream, so it never touches the microphone. It
/// is synchronous and cheap; call it from a background task rather than a
/// foreground render tick.
pub fn capture_readiness() -> CaptureReadiness {
    let Some(_com) = ThreadCom::initialize_probe() else {
        return CaptureReadiness::Unavailable;
    };
    let enumerator: Result<IMMDeviceEnumerator, _> =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None::<&IUnknown>, CLSCTX_ALL) };
    let Ok(enumerator) = enumerator else {
        return CaptureReadiness::Unavailable;
    };
    match unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) } {
        Ok(_device) => CaptureReadiness::Ready,
        Err(error) if is_endpoint_not_found(error.code()) => CaptureReadiness::NoDevice,
        Err(_) => CaptureReadiness::Unavailable,
    }
}

// ---------------------------------------------------------------------------
// Windows-only tests: pure converter/stream state and fake workers only
// ---------------------------------------------------------------------------

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE_0;

    fn f32_bytes(samples: &[f32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    fn i16_bytes(samples: &[i16]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    fn i24_bytes(samples: &[i32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(samples.len() * 3);
        for sample in samples {
            let raw = sample.to_le_bytes();
            bytes.extend_from_slice(&raw[..3]);
        }
        bytes
    }

    fn i32_bytes(samples: &[i32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    fn format(sample_rate: u32, channels: u16, encoding: PcmEncoding) -> CaptureFormat {
        CaptureFormat::new(sample_rate, channels, encoding).unwrap()
    }

    #[test]
    fn float32_stereo_downmixes_clamps_and_sanitizes() {
        let fmt = format(16_000, 2, PcmEncoding::Float32);
        let mut converter = PcmConverter::new(fmt).unwrap();
        let mut input: Vec<f32> = vec![
            0.5,
            0.5, // 16384
            -0.5,
            -0.5, // -16384
            1.0,
            1.0, // 32767
            -1.0,
            -1.0, // -32768
            4.0,
            8.0, // both clamp to +1 -> 32767
            -4.0,
            -8.0, // both clamp to -1 -> -32768
            f32::NAN,
            0.5, // NaN -> 0, average .25 -> 8192
            f32::INFINITY,
            -1.0, // +inf -> +1, average 0
            0.0,
            -0.0, // 0
            0.25,
            0.0, // .125 -> 4096
        ];
        // Padding: eight stereo frames flush the kernel lookahead.
        input.extend(std::iter::repeat_n(0.0_f32, 16));
        let output = converter.convert(&f32_bytes(&input)).unwrap();
        assert_eq!(
            output,
            vec![
                16384, -16384, 32767, -32768, 32767, -32768, 8192, 0, 0, 4096
            ]
        );
    }

    #[test]
    fn int16_and_int32_decode_downmix_and_clamp() {
        // 10 real stereo frames + 8 zero frames: 16 kHz passes all 10 through.
        let int16_frames: [[i16; 2]; 10] = [
            [16384, 0],
            [-16384, -16384],
            [i16::MIN, i16::MIN],
            [i16::MAX, i16::MAX],
            [30000, 10000],
            [-30000, -10000],
            [0, 0],
            [2, 4],
            [100, -100],
            [32766, 32766],
        ];
        let mut int16_raw: Vec<i16> = int16_frames.iter().flatten().copied().collect();
        int16_raw.extend(std::iter::repeat_n(0, 16));
        let mut converter = PcmConverter::new(format(16_000, 2, PcmEncoding::Int16)).unwrap();
        let output = converter.convert(&i16_bytes(&int16_raw)).unwrap();
        assert_eq!(
            output,
            vec![8192, -16384, -32768, 32767, 20000, -20000, 0, 3, 0, 32766]
        );

        let int32_frames: [[i32; 2]; 10] = [
            [0x4000_0000, 0],
            [-0x4000_0000, -0x4000_0000],
            [i32::MIN, i32::MIN],
            [i32::MAX, i32::MAX],
            [0x2000_0000, -0x2000_0000],
            [i32::MIN, i32::MAX], // averages to about -0.5 LSB -> 0
            [0, 0],
            [1, 1],                     // rounds to 0
            [-1, -1],                   // rounds to 0
            [0x3000_0000, 0x1000_0000], // average 0.25 -> 8192
        ];
        let mut int32_raw: Vec<i32> = int32_frames.iter().flatten().copied().collect();
        int32_raw.extend(std::iter::repeat_n(0, 16));
        let mut converter = PcmConverter::new(format(16_000, 2, PcmEncoding::Int32)).unwrap();
        let output = converter.convert(&i32_bytes(&int32_raw)).unwrap();
        assert_eq!(
            output,
            vec![8192, -16384, -32768, 32767, 0, 0, 0, 0, 0, 8192]
        );
    }

    #[test]
    fn int24_packed_samples_decode_with_sign_extension() {
        let frames: [[i32; 2]; 10] = [
            [0x40_0000, 0],           // +0.25 average -> 8192
            [-0x40_0000, -0x40_0000], // -0.5 -> -16384
            [-0x80_0000, -0x80_0000], // -1.0 -> -32768
            [0x7F_FFFF, 0x7F_FFFF],   // +max -> 32767
            [0x20_0000, -0x20_0000],  // 0
            [-0x20_0000, 0],          // -0.125 -> -4096
            [0, 0],
            [0x00_0100, 0x00_0100],   // +256 -> +1 LSB
            [-0x00_0100, -0x00_0100], // -256 -> -1 LSB
            [0x7F_FF00, 0x7F_FD00],   // average (32767 + 32765) / 2 = 32766 LSB
        ];
        let mut raw: Vec<i32> = frames.iter().flatten().copied().collect();
        raw.extend(std::iter::repeat_n(0, 16));
        let bytes = i24_bytes(&raw);
        assert_eq!(bytes.len(), raw.len() * 3);
        let mut converter = PcmConverter::new(format(16_000, 2, PcmEncoding::Int24)).unwrap();
        let output = converter.convert(&bytes).unwrap();
        assert_eq!(
            output,
            vec![8192, -16384, -32768, 32767, 0, -4096, 0, 1, -1, 32766]
        );
    }

    #[test]
    fn arbitrary_channel_counts_average_to_mono() {
        for channels in [1u16, 2, 3, 4, 5, 6, 8, 16] {
            let bases: [f32; 16] = [
                0.5, -0.5, 0.25, -0.25, 0.0, 0.75, -0.75, 0.125, -0.125, 0.6, -0.6, 0.375, -0.625,
                0.5, -0.5, 0.0625,
            ];
            let mut raw = Vec::with_capacity(24 * usize::from(channels));
            for &base in &bases {
                for channel in 0..channels {
                    // Symmetric tiny channel offsets sum to zero, so the
                    // average stays `base` for every channel count and never
                    // trips the input clamp (|base| + max offset <= 0.9).
                    let offset = 0.02 * (f32::from(channel) - f32::from(channels - 1) / 2.0);
                    raw.push(base + offset);
                }
            }
            raw.extend(std::iter::repeat_n(0.0_f32, 8 * usize::from(channels)));
            let mut converter =
                PcmConverter::new(format(16_000, channels, PcmEncoding::Float32)).unwrap();
            let output = converter.convert(&f32_bytes(&raw)).unwrap();
            assert_eq!(output.len(), bases.len(), "channels={channels}");
            for (produced, &base) in output.iter().zip(&bases) {
                let expected = pcm16(f64::from(base));
                assert!(
                    i32::from(*produced).abs_diff(i32::from(expected)) <= 1,
                    "channels={channels} produced={produced} expected={expected}"
                );
            }
        }

        // Explicit 6-channel mix: (0.6 + 0.4 + 0.2 + 0.8 + 0.0 + 1.0) / 6 = 0.5.
        let six = [0.6_f32, 0.4, 0.2, 0.8, 0.0, 1.0];
        let mut converter = PcmConverter::new(format(16_000, 6, PcmEncoding::Float32)).unwrap();
        let mut raw = Vec::new();
        for _ in 0..8 {
            raw.extend_from_slice(&six);
        }
        raw.extend(std::iter::repeat_n(0.0_f32, 48));
        let output = converter.convert(&f32_bytes(&raw)).unwrap();
        assert_eq!(output.len(), 8);
        for sample in output {
            assert!(i32::from(sample).abs_diff(16384) <= 1, "sample={sample}");
        }
    }

    #[test]
    fn same_rate_passthrough_is_exact_across_buffer_boundaries() {
        let fmt = format(16_000, 1, PcmEncoding::Int16);
        let input: Vec<i16> = (0..2500_i32)
            .map(|index| ((index * 257) % 65536 - 32768) as i16)
            .collect();
        let mut padded = input.clone();
        padded.extend(std::iter::repeat_n(0_i16, 8));
        let bytes = i16_bytes(&padded);

        let mut whole = PcmConverter::new(fmt).unwrap();
        let whole_output = whole.convert(&bytes).unwrap();
        assert_eq!(whole_output, input);

        let mut split = PcmConverter::new(fmt).unwrap();
        let mut split_output = Vec::new();
        let pattern = [1usize, 2, 3, 7, 13, 31, 64, 5, 127, 160, 333];
        let mut offset = 0usize;
        let mut pattern_index = 0usize;
        while offset < padded.len() {
            let take = pattern[pattern_index % pattern.len()].min(padded.len() - offset);
            split_output.extend(
                split
                    .convert(&i16_bytes(&padded[offset..offset + take]))
                    .unwrap(),
            );
            offset += take;
            pattern_index += 1;
        }
        assert_eq!(split_output, whole_output);
    }

    #[test]
    fn resampling_is_split_invariant_at_many_rates() {
        for rate in [
            8_000u32, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 96_000, 192_000,
        ] {
            let frames = (rate / 4) as usize; // 250 ms of input
            let raw: Vec<f32> = (0..frames)
                .map(|index| {
                    let t = index as f64 / f64::from(rate);
                    (0.6 * (std::f64::consts::TAU * 330.0 * t).sin()
                        + 0.2 * (std::f64::consts::TAU * 97.0 * t).cos()) as f32
                })
                .collect();
            let bytes = f32_bytes(&raw);
            let fmt = format(rate, 1, PcmEncoding::Float32);

            let mut whole = PcmConverter::new(fmt).unwrap();
            let whole_output = whole.convert(&bytes).unwrap();
            assert!(!whole_output.is_empty(), "rate={rate}");

            let mut split = PcmConverter::new(fmt).unwrap();
            let mut split_output = Vec::new();
            let pattern = [1usize, 2, 3, 5, 7, 11, 16, 23, 32, 61, 100, 127];
            let mut frame_offset = 0usize;
            let mut pattern_index = 0usize;
            while frame_offset < frames {
                let take = pattern[pattern_index % pattern.len()].min(frames - frame_offset);
                let slice = &bytes[frame_offset * 4..(frame_offset + take) * 4];
                split_output.extend(split.convert(slice).unwrap());
                frame_offset += take;
                pattern_index += 1;
            }
            assert_eq!(split_output, whole_output, "rate={rate}");

            // The streaming kernel holds back roughly half its width as
            // lookahead: fewer than one millisecond of output at every rate.
            let ideal = (frames as f64 * f64::from(SAMPLE_RATE) / f64::from(rate)) as usize;
            let delay = ideal.saturating_sub(whole_output.len());
            assert!(
                delay <= 32,
                "rate={rate} ideal={ideal} produced={}",
                whole_output.len()
            );
        }
    }

    #[test]
    fn stereo_resampling_across_packet_boundaries_matches_whole_buffer() {
        let fmt = format(48_000, 2, PcmEncoding::Float32);
        let frames = 4_800usize; // 100 ms stereo
        let mut raw = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let t = index as f64 / 48_000.0;
            let left = (0.5 * (std::f64::consts::TAU * 440.0 * t).sin()) as f32;
            let right = (0.3 * (std::f64::consts::TAU * 220.0 * t).cos()) as f32;
            raw.push(left);
            raw.push(right);
        }
        let bytes = f32_bytes(&raw);

        let mut whole = PcmConverter::new(fmt).unwrap();
        let whole_output = whole.convert(&bytes).unwrap();
        assert!(!whole_output.is_empty());

        let mut split = PcmConverter::new(fmt).unwrap();
        let mut split_output = Vec::new();
        let pattern = [1usize, 3, 4, 9, 17, 50, 127, 480];
        let mut frame_offset = 0usize;
        let mut pattern_index = 0usize;
        while frame_offset < frames {
            let take = pattern[pattern_index % pattern.len()].min(frames - frame_offset);
            let slice = &bytes[frame_offset * 8..(frame_offset + take) * 8];
            split_output.extend(split.convert(slice).unwrap());
            frame_offset += take;
            pattern_index += 1;
        }
        assert_eq!(split_output, whole_output);
    }

    #[test]
    fn resampler_tracks_a_sine_across_rates() {
        for rate in [8_000u32, 11_025, 16_000, 22_050, 44_100, 48_000, 96_000] {
            let frames = (rate / 2) as usize; // 500 ms
            let frequency = 440.0_f64;
            let amplitude = 0.5_f64;
            let raw: Vec<f32> = (0..frames)
                .map(|index| {
                    let t = index as f64 / f64::from(rate);
                    (amplitude * (std::f64::consts::TAU * frequency * t).sin()) as f32
                })
                .collect();
            let fmt = format(rate, 1, PcmEncoding::Float32);
            let output = PcmConverter::new(fmt)
                .unwrap()
                .convert(&f32_bytes(&raw))
                .unwrap();
            assert!(output.len() > 7_500, "rate={rate} len={}", output.len());

            // Skip the start-up transient where the kernel looks at silence
            // before frame zero; the rest is zero-phase band-limited output.
            let mut worst = 0i32;
            for (index, &produced) in output.iter().enumerate().skip(96) {
                let t = index as f64 / f64::from(SAMPLE_RATE);
                let expected = pcm16(amplitude * (std::f64::consts::TAU * frequency * t).sin());
                worst = worst.max(i32::from(produced).abs_diff(i32::from(expected)) as i32);
            }
            // 0.02 full scale is generous for a 16-bit ASR feed while still
            // catching a wrong rate, wrong offset or dropped samples.
            assert!(worst <= 655, "rate={rate} worst_error={worst} LSB");
        }
    }

    #[test]
    fn full_scale_square_wave_saturates_without_wrapping() {
        let fmt = format(48_000, 1, PcmEncoding::Float32);
        let mut raw = Vec::with_capacity(2_880);
        raw.extend(std::iter::repeat_n(1.0_f32, 480));
        raw.extend(std::iter::repeat_n(-1.0_f32, 480));
        raw.extend(std::iter::repeat_n(1.0_f32, 480));
        raw.extend(std::iter::repeat_n(-1.0_f32, 480));
        raw.extend(std::iter::repeat_n(1.0_f32, 480));
        raw.extend(std::iter::repeat_n(-1.0_f32, 480));
        // Push beyond full scale too; float inputs must clamp at decode.
        raw.extend(std::iter::repeat_n(3.0_f32, 240));
        raw.extend(std::iter::repeat_n(-3.0_f32, 240));
        // 8 input frames of lookahead padding.
        raw.extend(std::iter::repeat_n(0.0_f32, 24));
        let output = PcmConverter::new(fmt)
            .unwrap()
            .convert(&f32_bytes(&raw))
            .unwrap();

        assert!(output.contains(&32767));
        assert!(output.contains(&-32768));
        // Output positions map to input position 3 * n. Stay away from filter
        // edges: the plateau must keep its sign, proving overshoot was clamped
        // rather than wrapped around i16.
        // Each output position maps to input position 3 * n, so 480-sample
        // plateaus correspond to 160-output plateaus.
        assert!(output[100] > 30_000, "output[100]={}", output[100]);
        assert!(output[240] < -30_000, "output[240]={}", output[240]);
        assert!(output[400] > 30_000, "output[400]={}", output[400]);
        assert!(output[560] < -30_000, "output[560]={}", output[560]);
        assert!(output[720] > 30_000, "output[720]={}", output[720]);
        assert!(output[880] < -30_000, "output[880]={}", output[880]);
        assert!(output[1_000] > 30_000, "output[1000]={}", output[1_000]);
        assert!(output[1_080] < -30_000, "output[1080]={}", output[1_080]);
        // The overshoot itself lives at the transition positions.
        let around_edge = &output[148..172];
        assert!(
            around_edge.contains(&32767) && around_edge.contains(&-32768),
            "edge={around_edge:?}"
        );
    }

    #[test]
    fn rejects_malformed_or_unaligned_packets() {
        let fmt = format(48_000, 2, PcmEncoding::Float32);
        let mut converter = PcmConverter::new(fmt).unwrap();
        // 4 bytes is half a stereo float frame.
        let error = converter.convert(&[0u8; 4]).unwrap_err();
        assert!(matches!(error, AudioError::Io(ref message) if message.contains("frames")));
        // Empty packets are harmless and produce nothing.
        assert!(converter.convert(&[]).unwrap().is_empty());
        assert!(converter.convert_silence(0).is_empty());
        // A valid packet after the error still converts (10 ms of silence).
        let recovered = converter.convert(&vec![0u8; 8 * 480]).unwrap();
        assert!(!recovered.is_empty());
        assert!(recovered.iter().all(|&sample| sample == 0));
    }

    fn base_wave_format(
        tag: u16,
        channels: u16,
        rate: u32,
        bits: u16,
        block_align: u16,
        cb_size: u16,
    ) -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: tag,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: bits,
            cbSize: cb_size,
        }
    }

    fn parse_extensible(
        channels: u16,
        rate: u32,
        bits: u16,
        block_align: u16,
        valid_bits: u16,
        subformat: GUID,
    ) -> Result<CaptureFormat, AudioError> {
        let extended = WAVEFORMATEXTENSIBLE {
            Format: base_wave_format(
                WAVE_FORMAT_EXTENSIBLE_TAG,
                channels,
                rate,
                bits,
                block_align,
                22,
            ),
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: valid_bits,
            },
            dwChannelMask: 0,
            SubFormat: subformat,
        };
        let pointer = (&extended as *const WAVEFORMATEXTENSIBLE).cast::<WAVEFORMATEX>();
        unsafe { parse_mix_format(pointer) }
    }

    fn parse_base(format: &WAVEFORMATEX) -> Result<CaptureFormat, AudioError> {
        unsafe { parse_mix_format(format as *const WAVEFORMATEX) }
    }

    #[test]
    fn parses_plain_and_extensible_mix_formats() {
        // Plain PCM16 mono 48 kHz (common communication-mode style endpoint).
        let pcm16 = base_wave_format(WAVE_FORMAT_PCM_TAG, 1, 48_000, 16, 2, 0);
        assert_eq!(
            parse_base(&pcm16).unwrap(),
            format(48_000, 1, PcmEncoding::Int16)
        );

        // Plain float32 stereo 48 kHz (the usual shared-mode mix format).
        let float = base_wave_format(WAVE_FORMAT_IEEE_FLOAT_TAG, 2, 48_000, 32, 8, 0);
        assert_eq!(
            parse_base(&float).unwrap(),
            format(48_000, 2, PcmEncoding::Float32)
        );

        // Extensible float32 stereo 48 kHz.
        assert_eq!(
            parse_extensible(2, 48_000, 32, 8, 32, SUBTYPE_IEEE_FLOAT).unwrap(),
            format(48_000, 2, PcmEncoding::Float32)
        );
        // Extensible packed int24 6 channels 48 kHz (surround array).
        assert_eq!(
            parse_extensible(6, 48_000, 24, 18, 24, SUBTYPE_PCM).unwrap(),
            format(48_000, 6, PcmEncoding::Int24)
        );
        // Extensible int32 stereo 44.1 kHz.
        assert_eq!(
            parse_extensible(2, 44_100, 32, 8, 32, SUBTYPE_PCM).unwrap(),
            format(44_100, 2, PcmEncoding::Int32)
        );
        // 24 valid bits in a 32-bit container: decoded as left-justified int32.
        assert_eq!(
            parse_extensible(2, 48_000, 32, 8, 24, SUBTYPE_PCM).unwrap(),
            format(48_000, 2, PcmEncoding::Int32)
        );
        // Plain int32 PCM and plain int24 PCM.
        let pcm32 = base_wave_format(WAVE_FORMAT_PCM_TAG, 2, 96_000, 32, 8, 0);
        assert_eq!(
            parse_base(&pcm32).unwrap(),
            format(96_000, 2, PcmEncoding::Int32)
        );
        let pcm24 = base_wave_format(WAVE_FORMAT_PCM_TAG, 2, 44_100, 24, 6, 0);
        assert_eq!(
            parse_base(&pcm24).unwrap(),
            format(44_100, 2, PcmEncoding::Int24)
        );
    }

    #[test]
    fn rejects_unsupported_or_malformed_mix_formats() {
        let expect_unsupported = |result: Result<CaptureFormat, AudioError>| match result {
            Err(AudioError::Io(message)) => {
                assert!(
                    message.starts_with("unsupported audio capture format"),
                    "message={message}"
                );
            }
            other => panic!("expected unsupported format error, got {other:?}"),
        };

        // Non-PCM format tags (A-law, ADPCM, ...).
        expect_unsupported(parse_base(&base_wave_format(0x0006, 1, 8_000, 8, 1, 0)));
        expect_unsupported(parse_base(&base_wave_format(0x0002, 1, 44_100, 4, 256, 0)));
        // PCM bit depths the converter does not decode.
        expect_unsupported(parse_base(&base_wave_format(
            WAVE_FORMAT_PCM_TAG,
            1,
            16_000,
            8,
            1,
            0,
        )));
        expect_unsupported(parse_base(&base_wave_format(
            WAVE_FORMAT_PCM_TAG,
            2,
            48_000,
            64,
            16,
            0,
        )));
        // Float 64 is not part of the supported float32 format.
        expect_unsupported(parse_base(&base_wave_format(
            WAVE_FORMAT_IEEE_FLOAT_TAG,
            2,
            48_000,
            64,
            16,
            0,
        )));
        // Unknown extensible subformat.
        expect_unsupported(parse_extensible(
            2,
            48_000,
            32,
            8,
            32,
            GUID::from_u128(0x0000_0092_0000_0010_8000_00aa_0038_9b71),
        ));
        // Extensible PCM 8-bit is unsupported.
        expect_unsupported(parse_extensible(1, 16_000, 8, 1, 8, SUBTYPE_PCM));
        // Block alignment inconsistent with channels * container bytes.
        expect_unsupported(parse_base(&base_wave_format(
            WAVE_FORMAT_IEEE_FLOAT_TAG,
            2,
            48_000,
            32,
            4,
            0,
        )));
        expect_unsupported(parse_extensible(6, 48_000, 24, 12, 24, SUBTYPE_PCM));
        // Zero channels / zero rate.
        expect_unsupported(parse_base(&base_wave_format(
            WAVE_FORMAT_PCM_TAG,
            0,
            48_000,
            16,
            2,
            0,
        )));
        expect_unsupported(parse_base(&base_wave_format(
            WAVE_FORMAT_PCM_TAG,
            1,
            0,
            16,
            2,
            0,
        )));
        // Truncated extensible header: no SubFormat GUID is present.
        let truncated = base_wave_format(WAVE_FORMAT_EXTENSIBLE_TAG, 2, 48_000, 32, 8, 0);
        expect_unsupported(parse_base(&truncated));
        // Null pointer is an error, never a dereference.
        assert!(unsafe { parse_mix_format(std::ptr::null()) }.is_err());
        // A valid format still parses after all the rejects.
        assert_eq!(
            parse_extensible(2, 48_000, 32, 8, 32, SUBTYPE_FLOAT).unwrap(),
            format(48_000, 2, PcmEncoding::Float32)
        );
    }

    /// A tiny alias to keep the valid case above readable.
    const SUBTYPE_FLOAT: GUID = SUBTYPE_IEEE_FLOAT;

    #[test]
    fn produces_only_full_1600_sample_chunks_from_48k_stereo_packets() {
        let fmt = format(48_000, 2, PcmEncoding::Float32);
        let mut stream = CaptureStream::new(fmt, None).unwrap();
        let mut all_chunks = Vec::new();
        // 1001 packets of 10 ms (480 frames) stereo float32 = 10.01 s.
        for _ in 0..1001 {
            let packet: Vec<f32> = std::iter::repeat_n([0.25_f32, 0.25_f32], 480)
                .flatten()
                .collect();
            let chunks = stream.push_interleaved(&f32_bytes(&packet)).unwrap();
            for chunk in chunks {
                assert_eq!(chunk.len(), CHUNK_SAMPLES);
                assert_eq!(CHUNK_SAMPLES, 1_600);
                all_chunks.push(chunk);
            }
        }
        assert_eq!(all_chunks.len(), 100);
        assert_eq!(stream.emitted_chunks(), 100);
        assert!(!stream.is_finished());
        // 10.01 s yields 160152 outputs: 100 full chunks plus 152 pending.
        assert_eq!(stream.pending.len(), 152);
        // Steady-state audio is 0.25 full scale = 8192 (filter edges aside).
        assert!(i32::from(all_chunks[1][800]).abs_diff(8192) <= 2);
        assert!(i32::from(all_chunks[50][1234]).abs_diff(8192) <= 1);
        // Every chunk is exactly 100 ms of 16 kHz mono PCM16.
        assert_eq!(CHUNK_SAMPLES * 2, 3_200);
        assert_eq!(CHUNK_DURATION, Duration::from_millis(100));
    }

    #[test]
    fn single_rate_chunks_accumulate_across_packets_and_silence() {
        let fmt = format(16_000, 1, PcmEncoding::Int16);
        let mut stream = CaptureStream::new(fmt, None).unwrap();
        // 1000 frames at 16 kHz -> 992 outputs (8 held as lookahead).
        let chunks = stream
            .push_interleaved(&i16_bytes(&vec![1000_i16; 1000]))
            .unwrap();
        assert!(chunks.is_empty());
        assert_eq!(stream.pending.len(), 992);
        // Odd packet sizes keep completing the same 100 ms chunk.
        let mut emitted = Vec::new();
        for size in [1usize, 7, 200, 392, 8] {
            let packet = vec![1000_i16; size];
            for chunk in stream.push_interleaved(&i16_bytes(&packet)).unwrap() {
                emitted.push(chunk);
            }
        }
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].len(), CHUNK_SAMPLES);
        assert!(emitted[0].iter().all(|&sample| sample == 1000));
        assert_eq!(stream.pending.len(), 0);

        // Silent packets advance the clock and produce zero samples.
        let mut silent = CaptureStream::new(fmt, None).unwrap();
        assert!(silent.push_silence(1_000).is_empty());
        assert!(silent.push_silence(300).is_empty());
        assert_eq!(silent.pending.len(), 1_292);
        let chunks = silent.push_silence(308);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), CHUNK_SAMPLES);
        assert!(chunks[0].iter().all(|&sample| sample == 0));
        assert_eq!(silent.pending.len(), 0);
    }

    #[test]
    fn max_session_caps_chunks_and_ignores_later_audio() {
        let fmt = format(16_000, 1, PcmEncoding::Int16);
        assert_eq!(max_chunks_for(None), None);
        assert_eq!(max_chunks_for(Some(Duration::ZERO)), Some(0));
        assert_eq!(max_chunks_for(Some(Duration::from_millis(99))), Some(0));
        assert_eq!(max_chunks_for(Some(Duration::from_millis(100))), Some(1));
        assert_eq!(max_chunks_for(Some(Duration::from_millis(199))), Some(1));
        assert_eq!(max_chunks_for(Some(Duration::from_millis(250))), Some(2));
        assert_eq!(max_chunks_for(Some(Duration::from_secs(2))), Some(20));
        assert_eq!(max_chunks_for(Some(Duration::MAX)), Some(u64::MAX));

        for (max_session, expected_chunks) in [
            (Duration::ZERO, 0u64),
            (Duration::from_millis(50), 0),
            (Duration::from_millis(100), 1),
            (Duration::from_millis(150), 1),
            (Duration::from_millis(250), 2),
            (Duration::from_millis(1_000), 10),
        ] {
            // 13 pushes of 1608 frames = 20904 outputs, enough for 13 chunks
            // if the cap were not enforced.
            let mut stream = CaptureStream::new(fmt, Some(max_session)).unwrap();
            let packet = i16_bytes(&vec![321_i16; 1_608]);
            let mut chunks = Vec::new();
            for _ in 0..13 {
                chunks.extend(stream.push_interleaved(&packet).unwrap());
            }
            assert_eq!(chunks.len() as u64, expected_chunks, "max={max_session:?}");
            assert!(chunks.iter().all(|chunk| chunk.len() == CHUNK_SAMPLES));
            assert_eq!(stream.emitted_chunks(), expected_chunks);
            assert!(stream.is_finished(), "max={max_session:?}");
            // Once capped, later packets (even malformed ones) are ignored.
            assert!(stream.push_interleaved(&[0u8; 3]).unwrap().is_empty());
            assert!(stream.push_silence(100_000).is_empty());
            assert_eq!(stream.emitted_chunks(), expected_chunks);
        }

        // Unlimited streams keep producing and never self-finish.
        let mut unlimited = CaptureStream::new(fmt, None).unwrap();
        let packet = i16_bytes(&vec![10_i16; 1_608]);
        let mut total = 0u64;
        for _ in 0..30 {
            total += unlimited.push_interleaved(&packet).unwrap().len() as u64;
        }
        assert_eq!(total, 30);
        assert_eq!(unlimited.emitted_chunks(), 30);
        assert!(!unlimited.is_finished());
    }

    #[test]
    fn session_limit_expires_at_the_wall_clock_bound() {
        let limit = SessionLimit::new(Some(Duration::from_millis(150)));
        assert!(!limit.expired(Duration::ZERO));
        assert!(!limit.expired(Duration::from_millis(149)));
        assert!(limit.expired(Duration::from_millis(150)));
        assert!(limit.expired(Duration::from_secs(60)));

        let unlimited = SessionLimit::new(None);
        assert!(!unlimited.expired(Duration::ZERO));
        assert!(!unlimited.expired(Duration::from_secs(24 * 60 * 60)));
        assert!(!unlimited.expired(Duration::MAX));

        let immediate = SessionLimit::new(Some(Duration::ZERO));
        assert!(immediate.expired(Duration::ZERO));
    }

    /// Build a `WasapiSource` around an in-memory fake worker using the same
    /// fields and channel protocol as [`WasapiSource::open`], without touching
    /// any audio device.
    fn test_source<F>(
        worker: F,
        started: Instant,
        max_session: Option<Duration>,
    ) -> (WasapiSource, Arc<AtomicBool>)
    where
        F: FnOnce(Arc<AtomicBool>, mpsc::Sender<CaptureEvent>) + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel(EVENT_CAPACITY);
        let (done_sender, done_receiver) = oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            worker(worker_stop, sender);
            drop(done_sender);
        });
        (
            WasapiSource {
                receiver,
                stop: Arc::clone(&stop),
                worker: Some(handle),
                done: Some(done_receiver),
                started,
                limit: SessionLimit::new(max_session),
                finished: false,
            },
            stop,
        )
    }

    #[tokio::test]
    async fn explicit_stop_is_bounded_idempotent_and_discards_queued_audio() {
        let (mut source, stop) = test_source(
            |stop, sender| {
                let _ = sender.try_send(CaptureEvent::Chunk(vec![7_i16; CHUNK_SAMPLES]));
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
            Instant::now(),
            None,
        );
        let first = source.next_chunk().await.unwrap().unwrap();
        assert_eq!(first.len(), CHUNK_SAMPLES);
        let stop_started = Instant::now();
        source.stop().await;
        let stop_elapsed = stop_started.elapsed();
        assert!(
            stop_elapsed < STOP_GRACE + Duration::from_millis(100),
            "stop took {stop_elapsed:?}"
        );
        assert!(stop.load(Ordering::Acquire));
        assert!(source.worker.is_none());
        assert!(source.finished);
        // Idempotent and immediate after the worker is gone.
        let second_started = Instant::now();
        source.stop().await;
        assert!(second_started.elapsed() < Duration::from_millis(100));
        assert_eq!(source.next_chunk().await.unwrap(), None);
    }

    #[tokio::test]
    async fn worker_failure_is_delivered_once_then_ends() {
        let (mut source, _stop) = test_source(
            |_stop, sender| {
                let _ = sender.try_send(CaptureEvent::Failed(AudioError::Io(
                    "the audio capture device was disconnected or invalidated".to_string(),
                )));
            },
            Instant::now(),
            None,
        );
        let error = source.next_chunk().await.unwrap_err();
        assert_eq!(
            error,
            AudioError::Io("the audio capture device was disconnected or invalidated".to_string())
        );
        assert!(source.worker.is_none());
        assert_eq!(source.next_chunk().await.unwrap(), None);
    }

    #[tokio::test]
    async fn worker_that_ends_cleanly_yields_none() {
        let (mut source, _stop) = test_source(|_stop, _sender| {}, Instant::now(), None);
        assert_eq!(source.next_chunk().await.unwrap(), None);
        assert!(source.worker.is_none());
    }

    #[tokio::test]
    async fn max_session_stops_the_source_even_with_audio_queued() {
        // Simulate a session that has already run past its 100 ms bound.
        let started = Instant::now()
            .checked_sub(Duration::from_millis(150))
            .expect("clock supports subtracting 150 ms");
        let (mut source, stop) = test_source(
            |stop, sender| {
                let _ = sender.try_send(CaptureEvent::Chunk(vec![9_i16; CHUNK_SAMPLES]));
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
            started,
            Some(Duration::from_millis(100)),
        );
        let next = source.next_chunk().await.unwrap();
        assert_eq!(next, None);
        assert!(stop.load(Ordering::Acquire));
        assert!(source.finished);
        assert!(source.worker.is_none());
        assert_eq!(source.next_chunk().await.unwrap(), None);
    }

    #[test]
    fn dropping_a_backpressured_source_never_hangs() {
        let exited = Arc::new(AtomicBool::new(false));
        let worker_exited = Arc::clone(&exited);
        // This worker tries to queue far more than the 64-event capacity using
        // the real retrying send helper, so it is blocked on backpressure when
        // the consumer drops the source.
        let (source, stop) = test_source(
            move |stop, sender| {
                for _ in 0..1_000 {
                    if !send_event(
                        &sender,
                        CaptureEvent::Chunk(vec![1_i16; CHUNK_SAMPLES]),
                        &stop,
                    ) {
                        break;
                    }
                }
                worker_exited.store(true, Ordering::Release);
            },
            Instant::now(),
            None,
        );
        std::thread::sleep(Duration::from_millis(20));
        assert!(!stop.load(Ordering::Acquire));
        let drop_started = Instant::now();
        drop(source);
        let drop_elapsed = drop_started.elapsed();
        assert!(stop.load(Ordering::Acquire));
        assert!(
            drop_elapsed < STOP_GRACE + Duration::from_millis(100),
            "drop took {drop_elapsed:?}"
        );
        // The worker observes stop on its next retry and cleans up by itself.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !exited.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(exited.load(Ordering::Acquire), "fake worker did not exit");
    }
}
