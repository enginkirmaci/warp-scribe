// SPDX-License-Identifier: MIT
//
// Portions of this module are derived from omarchy-scribe (MIT,
// Copyright (c) 2026 Scribe contributors); fresh playback seam and Warp
// Scribe cache path. See LICENSE/NOTICE.
//! Generated, cached start/stop/error cues (T28).
//!
//! Three short tones are synthesised in Rust at first use and cached under
//! `~/.warp/scribe/cues/`; no binary assets are committed. Every file is
//! 48 kHz, mono, 16-bit PCM with a short linear fade in and out so starting or
//! stopping a cue never clicks in the speakers.
//!
//! Playback is behind [`Playback`] so the controller can inject a fake in
//! tests and so a missing/failed `pw-play` never fails a dictation. Cue
//! generation errors and playback errors are returned to the caller and are
//! deliberately non-fatal.

#[cfg(test)]
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::paths::{Paths, ensure_private_dir, tighten_private_file, write_private_atomic};

/// Sample rate of every generated cue and of the WAV header written for it.
pub const SAMPLE_RATE: u32 = 48_000;
/// Generated cues are mono.
pub const CHANNELS: u16 = 1;
/// Generated cues are signed 16-bit PCM.
pub const BITS_PER_SAMPLE: u16 = 16;
/// Length of the linear fade at each end of a cue.
pub const FADE_MS: u32 = 5;

/// Peak amplitude of the sine, about −12 dBFS: audible but not startling.
const AMPLITUDE: f64 = 0.25;
/// RIFF header plus the `fmt ` and `data` chunk headers.
const HEADER_BYTES: usize = 44;
/// One generated sine cue.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    /// Frequency in hertz.
    pub frequency_hz: f64,
    /// Duration in milliseconds.
    pub duration_ms: u32,
}

impl Tone {
    /// Define a tone. The duration is rounded down to whole samples.
    pub const fn new(frequency_hz: f64, duration_ms: u32) -> Self {
        Self {
            frequency_hz,
            duration_ms,
        }
    }

    /// Number of samples in this tone at [`SAMPLE_RATE`].
    pub fn sample_count(&self) -> usize {
        (u64::from(SAMPLE_RATE) * u64::from(self.duration_ms) / 1_000) as usize
    }

    /// Encode this tone as a complete mono 16-bit PCM WAV file.
    pub fn wav(&self) -> Vec<u8> {
        let samples = self.samples();
        let data_len = (samples.len() * 2) as u32;
        let mut wav = Vec::with_capacity(HEADER_BYTES + samples.len() * 2);

        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");

        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&CHANNELS.to_le_bytes());
        wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        wav.extend_from_slice(&(SAMPLE_RATE * u32::from(CHANNELS) * 2).to_le_bytes());
        wav.extend_from_slice(&(CHANNELS * 2).to_le_bytes());
        wav.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());

        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }

    fn samples(&self) -> Vec<i16> {
        let count = self.sample_count();
        let fade = ((u64::from(SAMPLE_RATE) * u64::from(FADE_MS) / 1_000) as usize).min(count / 2);
        let mut samples = Vec::with_capacity(count);

        for index in 0..count {
            let seconds = index as f64 / f64::from(SAMPLE_RATE);
            let mut envelope = AMPLITUDE;
            if fade > 0 {
                if index < fade {
                    envelope *= index as f64 / fade as f64;
                } else if index >= count - fade {
                    envelope *= (count - 1 - index) as f64 / fade as f64;
                }
            }
            let value = (2.0 * std::f64::consts::PI * self.frequency_hz * seconds).sin()
                * envelope
                * f64::from(i16::MAX);
            samples.push(value.round().clamp(-32_768.0, 32_767.0) as i16);
        }
        samples
    }
}

/// The start cue: 880 Hz for 80 ms.
pub const START: Tone = Tone::new(880.0, 80);
/// The stop cue: 587 Hz (D5) for 100 ms.
pub const STOP: Tone = Tone::new(587.0, 100);
/// The error cue: 311 Hz (E♭4) for 180 ms.
pub const ERROR: Tone = Tone::new(311.0, 180);

/// A named cue the controller can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    /// Recording started.
    Start,
    /// Recording stopped and transcription began.
    Stop,
    /// The session failed.
    Error,
}

impl Cue {
    /// Every cue, in a stable order.
    pub const ALL: [Cue; 3] = [Cue::Start, Cue::Stop, Cue::Error];

    /// The tone this cue plays.
    pub const fn tone(self) -> Tone {
        match self {
            Self::Start => START,
            Self::Stop => STOP,
            Self::Error => ERROR,
        }
    }

    /// The file name used in the cache directory.
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Start => "start.wav",
            Self::Stop => "stop.wav",
            Self::Error => "error.wav",
        }
    }
}

/// The cache of generated cues, normally `~/.warp/scribe/cues/`.
#[derive(Debug, Clone)]
pub struct ToneBank {
    dir: PathBuf,
}

impl ToneBank {
    /// Place the cache under the app's cues directory.
    pub fn new(paths: &Paths) -> Self {
        Self::at(paths.cues_dir.clone())
    }

    /// Place the cache in an explicit directory; useful for tests.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The cache directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of `cue` whether or not the file has been generated yet.
    pub fn path(&self, cue: Cue) -> PathBuf {
        self.dir.join(cue.file_name())
    }

    /// Generate `cue` if it is missing and return its path.
    ///
    /// First use creates a private directory/file (`0700`/`0600` on Unix,
    /// owner-only protected ACLs on Windows). Generation is atomic (a
    /// temporary file is renamed into place) so an interrupted process never
    /// leaves a truncated cue behind.
    pub fn ensure(&self, cue: Cue) -> io::Result<PathBuf> {
        ensure_private_dir(&self.dir)?;
        let path = self.path(cue);
        if !path.is_file() {
            write_private_atomic(&path, &cue.tone().wav())?;
        } else {
            // Tighten a file left behind by an older, looser version.
            tighten_private_file(&path)?;
        }
        Ok(path)
    }
}

/// Playback of one generated cue file. Tests inject a fake; production uses
/// [`SystemPlayback`] (`pw-play` on non-Windows, `winmm!PlaySoundW` on
/// Windows). Returning an error is normal (missing audio server/helper) and
/// must never fail a dictation.
pub type PlayFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

pub trait Playback: Send + Sync + 'static {
    fn play<'a>(&'a self, path: &'a Path) -> PlayFuture<'a>;
}

/// Production cue playback. On non-Windows platforms this runs `pw-play`,
/// detached and bounded by its own child lifetime: spawn failure is reported
/// and a late exit is ignored. On Windows the generated WAV is played through
/// `winmm!PlaySoundW` on a blocking worker with a bounded wait; a missing audio
/// device or a failed call is returned as an ordinary, non-fatal error.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemPlayback;

#[cfg(not(windows))]
impl Playback for SystemPlayback {
    fn play<'a>(&'a self, path: &'a Path) -> PlayFuture<'a> {
        Box::pin(async move {
            let mut command = tokio::process::Command::new("pw-play");
            command
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(false);
            let mut child = command
                .spawn()
                .map_err(|error| format!("pw-play is unavailable: {error}"))?;
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            Ok(())
        })
    }
}

#[cfg(windows)]
impl Playback for SystemPlayback {
    fn play<'a>(&'a self, path: &'a Path) -> PlayFuture<'a> {
        Box::pin(async move {
            let path = path.to_path_buf();
            play_wav_blocking(path).await
        })
    }
}

/// Play one generated WAV through `PlaySoundW` with `SND_SYNC` on a blocking
/// worker, so neither the winmm wait nor the I/O ever blocks the tokio
/// runtime. The run is bounded so a wedged audio driver can only turn a cue
/// into a non-fatal error, never delay a dictation indefinitely.
#[cfg(windows)]
async fn play_wav_blocking(path: PathBuf) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::time::Duration;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_FILENAME, SND_NODEFAULT, SND_SYNC};
    use windows::core::PCWSTR;

    /// Longest a single 80–180 ms cue may take before it is reported as failed.
    const CUE_PLAY_TIMEOUT: Duration = Duration::from_secs(2);

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err("the generated cue path contains an embedded NUL".to_string());
    }
    // PlaySoundW takes a NUL-terminated UTF-16 path.
    wide.push(0);

    let play = move || -> Result<(), String> {
        // SAFETY: `wide` is a live, NUL-terminated UTF-16 string for the whole
        // synchronous call; no module handle is supplied, and SND_NODEFAULT
        // keeps a missing/unplayable file from falling back to a system beep.
        let played = unsafe {
            PlaySoundW(
                PCWSTR(wide.as_ptr()),
                None,
                SND_FILENAME | SND_NODEFAULT | SND_SYNC,
            )
        };
        if played.as_bool() {
            Ok(())
        } else {
            Err("Windows could not play the generated cue".to_string())
        }
    };

    let (sender, receiver) = tokio::sync::oneshot::channel();
    let job = move || {
        let _ = sender.send(play());
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // Dropping the join handle detaches the worker; a cue that outlives
        // the bound finishes on its own and its late result is ignored.
        drop(handle.spawn_blocking(job));
        match tokio::time::timeout(CUE_PLAY_TIMEOUT, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the cue playback worker stopped unexpectedly".to_string()),
            Err(_) => Err("timed out while playing the cue".to_string()),
        }
    } else {
        let mut builder = std::thread::Builder::new();
        builder = builder.name("warp-scribe-cue".to_string());
        drop(
            builder
                .spawn(job)
                .map_err(|error| format!("cannot start the cue playback worker: {error}"))?,
        );
        receiver
            .await
            .map_err(|_| "the cue playback worker stopped unexpectedly".to_string())?
    }
}

/// A cue player: cache + enabled switch + playback seam. `tones = false`
/// short-circuits before generation or playback; errors are returned for the
/// caller to log and otherwise ignored.
#[derive(Clone)]
pub struct TonePlayer {
    enabled: Arc<AtomicBool>,
    bank: ToneBank,
    playback: Arc<dyn Playback>,
    warned: Arc<AtomicBool>,
}

impl std::fmt::Debug for TonePlayer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TonePlayer")
            .field("enabled", &self.enabled.load(Ordering::SeqCst))
            .field("dir", &self.bank.dir())
            .field("warned", &self.warned.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl TonePlayer {
    pub fn new(paths: &Paths, enabled: bool, playback: Arc<dyn Playback>) -> Self {
        Self::at(paths.cues_dir.clone(), enabled, playback)
    }

    pub fn at(dir: impl Into<PathBuf>, enabled: bool, playback: Arc<dyn Playback>) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            bank: ToneBank::at(dir),
            playback,
            warned: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn bank(&self) -> &ToneBank {
        &self.bank
    }

    /// Generate (if needed) and play one cue. A disabled player does no work
    /// and succeeds. A generation/playback failure is returned as a readable
    /// sentence without touching the dictation state.
    pub async fn play(&self, cue: Cue) -> Result<(), String> {
        if !self.enabled() {
            return Ok(());
        }
        let path = self
            .bank
            .ensure(cue)
            .map_err(|error| format!("cannot generate the {} cue: {error}", cue.file_name()))?;
        self.playback.play(&path).await
    }

    /// Play without making the caller handle a failure. A failing player/cache
    /// is warned about once per player instance, then silently ignored, so a
    /// missing `pw-play` never spams logs or fails/aborts dictation.
    pub async fn play_quiet(&self, cue: Cue) {
        if let Err(error) = self.play(cue).await
            && !self.warned.swap(true, Ordering::SeqCst)
        {
            tracing::warn!("cue playback skipped: {error}");
        }
    }

    /// Whether the one-time cue failure warning has been emitted (for
    /// diagnostics/tests).
    pub fn warning_count(&self) -> usize {
        usize::from(self.warned.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(wav: &[u8]) -> (u32, u16, u16, u32) {
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        let rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
        let channels = u16::from_le_bytes(wav[22..24].try_into().unwrap());
        let bits = u16::from_le_bytes(wav[34..36].try_into().unwrap());
        let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap());
        (rate, channels, bits, data_len)
    }

    fn samples(wav: &[u8]) -> Vec<i16> {
        wav[HEADER_BYTES..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect()
    }

    fn measured_frequency(tone: Tone) -> f64 {
        let pcm = samples(&tone.wav());
        let from = pcm.len() / 4;
        let to = pcm.len() * 3 / 4;
        let mut crossings = 0;
        for pair in pcm[from..to].windows(2) {
            if (pair[0] < 0 && pair[1] >= 0) || (pair[0] >= 0 && pair[1] < 0) {
                crossings += 1;
            }
        }
        let seconds = (to - from) as f64 / f64::from(SAMPLE_RATE);
        crossings as f64 / 2.0 / seconds
    }

    #[test]
    fn tones_wav_is_48k_mono_16bit_pcm() {
        let wav = START.wav();
        let (rate, channels, bits, data_len) = header(&wav);
        assert_eq!(rate, 48_000);
        assert_eq!(channels, 1);
        assert_eq!(bits, 16);
        assert_eq!(data_len as usize, wav.len() - HEADER_BYTES);
        assert_eq!(data_len as usize, START.sample_count() * 2);
    }

    #[test]
    fn tones_have_the_documented_durations_and_frequencies() {
        assert_eq!(START.sample_count(), 3_840);
        assert_eq!(STOP.sample_count(), 4_800);
        assert_eq!(ERROR.sample_count(), 8_640);
        for tone in [START, STOP, ERROR] {
            let measured = measured_frequency(tone);
            let error = (measured - tone.frequency_hz).abs() / tone.frequency_hz;
            assert!(
                error < 0.03,
                "{} Hz measured as {measured} Hz",
                tone.frequency_hz
            );
        }
    }

    #[test]
    fn tones_fade_in_and_out_so_they_cannot_click() {
        let pcm = samples(&START.wav());
        assert_eq!(pcm[0], 0);
        assert_eq!(*pcm.last().unwrap(), 0);
        let peak = |slice: &[i16]| {
            slice
                .iter()
                .map(|sample| sample.unsigned_abs())
                .max()
                .unwrap()
        };
        assert!(peak(&pcm[..120]) < peak(&pcm[1_000..1_500]));
    }

    #[test]
    fn tones_files_and_directory_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let bank = ToneBank::at(dir.path().join("cues"));
        let path = bank.ensure(Cue::Start).unwrap();
        assert_eq!(path, bank.path(Cue::Start));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(bank.dir()).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        #[cfg(windows)]
        {
            assert!(
                crate::windows_support::has_owner_only_acl(&path, false),
                "generated cue file must carry the owner-only file DACL"
            );
            assert!(
                crate::windows_support::has_owner_only_acl(bank.dir(), true),
                "cue cache directory must carry the owner-only directory DACL"
            );
        }
        let before = fs::metadata(&path).unwrap().len();
        bank.ensure(Cue::Start).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), before);
        assert!(!path.with_extension("wav.tmp").exists());
    }

    #[test]
    fn tones_cover_all_three_cues() {
        let dir = tempfile::tempdir().unwrap();
        let bank = ToneBank::at(dir.path());
        for cue in Cue::ALL {
            let path = bank.ensure(cue).unwrap();
            assert_eq!(path.file_name().unwrap().to_str().unwrap(), cue.file_name());
            assert!(path.is_file());
        }
    }

    #[test]
    fn tones_use_the_war_scribe_cues_directory() {
        let paths = Paths::for_home("/home/u");
        let bank = ToneBank::new(&paths);
        assert_eq!(bank.dir(), paths.cues_dir.as_path());
        assert_eq!(bank.dir(), Path::new("/home/u/.warp/scribe/cues"));
    }
}
