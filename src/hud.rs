//! Voice level and the overlay's thirteen-band spectrum.
//!
//! Ported from `omarchy-scribe`'s MIT `src/hud.rs` (Copyright (c) 2026 Engin
//! Kirmaci; see the repository's `LICENSE`/`NOTICE`). Only the recent-peak
//! meter, the 13-band FFT and the partial-text throttle move here; the old
//! Omarchy shell payload/IPC is not carried over. The old QML HUD is not used
//! or copied — the overlay draws these bands in GPUI (T24).

use std::time::Duration;

/// The number of frequency bands the overlay draws.
pub const BANDS: usize = 13;
/// How often a level frame is pushed while recording (old HUD cadence).
pub const LEVEL_INTERVAL: Duration = Duration::from_millis(80);
/// Minimum spacing between two partial-text cards (four per second).
pub const PARTIAL_INTERVAL: Duration = Duration::from_millis(250);
/// Characters kept from the end of a live partial hypothesis.
pub const PARTIAL_TAIL_CHARS: usize = 40;

/// Loudness the meter treats as the floor.
pub const FLOOR_DB: f32 = -60.0;
/// Dynamic range from the gate to a full level.
pub const RANGE_DB: f32 = 24.0;
/// The most sensitive the gate gets, under a very quiet room.
pub const GATE_DB: f32 = -50.0;
/// The gate never sits above this, so a loud room cannot leave the bars open.
pub const MAX_GATE_DB: f32 = -30.0;
/// How far above the room's own envelope speech has to rise to count.
pub const ROOM_MARGIN_DB: f32 = 10.0;
/// The room floor creeps back up at this rate once it has been quiet.
pub const ROOM_RELEASE_DB_PER_S: f32 = 2.0;
/// A 24 dB peak decays over three seconds.
pub const PEAK_RELEASE_DB_PER_S: f32 = 8.0;
/// The syllable envelope falls about 7 dB per 100 ms chunk.
pub const ENVELOPE_RELEASE_DB_PER_S: f32 = 72.0;
/// The edges of the log-spaced bands, in Hz.
const BAND_EDGES_HZ: [f32; BANDS + 1] = [
    80.0, 120.0, 170.0, 240.0, 340.0, 480.0, 680.0, 960.0, 1360.0, 1920.0, 2700.0, 3800.0, 5400.0,
    7600.0,
];
/// A silent band's floor.
const BAND_FLOOR_DB: f32 = -90.0;
/// An FFT that zero-pads a 1600-sample chunk to 2048 bins: 7.8 Hz per bin.
const FFT_SIZE: usize = 2048;
const SAMPLE_RATE_HZ: f32 = 16_000.0;
/// A band's envelope falls about 5 dB per 100 ms chunk.
const BAND_ENVELOPE_RELEASE_DB_PER_S: f32 = 48.0;
/// The visualizer's window: the voice's recent peak sits at the top, and a
/// band this far under it sits at the floor.
const BAND_REACH_DB: f32 = 36.0;
/// How much the display lifts the high bands, in dB, to compensate for the
/// steep natural roll-off of a voice.
const BAND_TILT_DB: [f32; BANDS] = [
    0.0, 0.0, 0.0, 3.0, 6.0, 9.0, 12.0, 16.0, 20.0, 24.0, 27.0, 30.0, 32.0,
];

/// The recent-peak meter the overlay's level and spectrum follow.
#[derive(Debug, Clone)]
pub struct LevelMeter {
    peak_db: f32,
    envelope_db: f32,
    /// The recent quietest envelope: the room, not the speaker.
    room_db: f32,
    bands: [BandMeter; BANDS],
    band_levels: [f32; BANDS],
    last: Option<std::time::Instant>,
    level: f32,
}

impl Default for LevelMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl LevelMeter {
    pub fn new() -> Self {
        Self {
            peak_db: FLOOR_DB,
            envelope_db: FLOOR_DB,
            room_db: FLOOR_DB,
            bands: [BandMeter::default(); BANDS],
            band_levels: [0.0; BANDS],
            last: None,
            level: 0.0,
        }
    }

    /// Fold one chunk in and return the new 0..1 level.
    pub fn push(&mut self, samples: &[i16], now: std::time::Instant) -> f32 {
        let peak = chunk_peak_dbfs(samples);
        let spectrum = spectrum_db(samples);
        let elapsed = match self.last {
            Some(last) => now.saturating_duration_since(last).as_secs_f32().min(0.5),
            None => 0.1,
        };
        self.last = Some(now);
        self.envelope_db = if peak >= self.envelope_db {
            peak
        } else {
            (self.envelope_db - ENVELOPE_RELEASE_DB_PER_S * elapsed).max(FLOOR_DB)
        };
        self.peak_db = (self.peak_db - PEAK_RELEASE_DB_PER_S * elapsed)
            .max(peak)
            .max(FLOOR_DB);
        if self.envelope_db < self.room_db {
            self.room_db = self.envelope_db;
        } else {
            self.room_db = (self.room_db + ROOM_RELEASE_DB_PER_S * elapsed).min(MAX_GATE_DB);
        }
        let gate = (self.peak_db - RANGE_DB)
            .max(self.room_db + ROOM_MARGIN_DB)
            .clamp(GATE_DB, MAX_GATE_DB);
        self.level = ((self.envelope_db - gate) / RANGE_DB).clamp(0.0, 1.0);
        let bottom = (self.peak_db - BAND_REACH_DB).max(self.room_db + ROOM_MARGIN_DB);
        let open = smoothstep(0.03, 0.2, self.level);
        let Self {
            bands, band_levels, ..
        } = self;
        for (index, band) in bands.iter_mut().enumerate() {
            band_levels[index] =
                band.push(spectrum[index], BAND_TILT_DB[index], bottom, open, elapsed);
        }
        self.level
    }

    /// The last level, for a card that changes phase between audio chunks.
    pub fn level(&self) -> f32 {
        self.level
    }

    /// The last thirteen band levels, 0..1, in ascending frequency.
    pub fn bands(&self) -> [f32; BANDS] {
        self.band_levels
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

/// One band's fast envelope.
#[derive(Debug, Clone, Copy)]
struct BandMeter {
    envelope_db: f32,
}

impl Default for BandMeter {
    fn default() -> Self {
        Self {
            envelope_db: BAND_FLOOR_DB,
        }
    }
}

impl BandMeter {
    fn push(&mut self, db: f32, tilt: f32, bottom: f32, open: f32, elapsed: f32) -> f32 {
        let db = db.clamp(BAND_FLOOR_DB, 0.0);
        self.envelope_db = if db >= self.envelope_db {
            db
        } else {
            (self.envelope_db - BAND_ENVELOPE_RELEASE_DB_PER_S * elapsed).max(BAND_FLOOR_DB)
        };
        let height = ((self.envelope_db + tilt - bottom) / BAND_REACH_DB).clamp(0.0, 1.0);
        height.powf(0.8) * open
    }
}

/// A smooth 0..1 gate between the two edges.
fn smoothstep(edge0: f32, edge1: f32, value: f32) -> f32 {
    let t = ((value - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The thirteen band levels of one chunk, in dBFS.
fn spectrum_db(samples: &[i16]) -> [f32; BANDS] {
    let mut levels = [BAND_FLOOR_DB; BANDS];
    if samples.len() < 64 {
        return levels;
    }
    let count = samples.len().min(FFT_SIZE);
    let mut re = [0.0f32; FFT_SIZE];
    let mut im = [0.0f32; FFT_SIZE];
    for (index, sample) in samples.iter().take(count).enumerate() {
        let window = 0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / count as f32).cos();
        re[index] = f32::from(*sample) / 32_768.0 * window;
    }
    fft(&mut re, &mut im);
    for (band, level) in levels.iter_mut().enumerate() {
        let low = bin_at(BAND_EDGES_HZ[band]);
        let high = bin_at(BAND_EDGES_HZ[band + 1]);
        let mut power = 0.0;
        for index in low..high {
            power += re[index] * re[index] + im[index] * im[index];
        }
        let amplitude = 4.0 * power.sqrt() / FFT_SIZE as f32;
        if amplitude > 1.0e-7 {
            *level = (20.0 * amplitude.log10()).clamp(BAND_FLOOR_DB, 0.0);
        }
    }
    levels
}

fn bin_at(hz: f32) -> usize {
    ((hz * FFT_SIZE as f32 / SAMPLE_RATE_HZ).round() as usize).clamp(1, FFT_SIZE / 2)
}

/// In-place iterative radix-2 FFT; `re` and `im` must be a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -std::f32::consts::TAU / len as f32;
        let (wlen_re, wlen_im) = (angle.cos(), angle.sin());
        let half = len / 2;
        let mut start = 0;
        while start < n {
            let (mut w_re, mut w_im) = (1.0f32, 0.0f32);
            for k in 0..half {
                let i = start + k;
                let j = i + half;
                let v_re = re[j] * w_re - im[j] * w_im;
                let v_im = re[j] * w_im + im[j] * w_re;
                let u_re = re[i];
                let u_im = im[i];
                re[i] = u_re + v_re;
                im[i] = u_im + v_im;
                re[j] = u_re - v_re;
                im[j] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// The loudest sample of a chunk in dBFS, clamped to the meter's floor.
pub fn chunk_peak_dbfs(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return FLOOR_DB;
    }
    let peak = samples
        .iter()
        .map(|sample| f32::from(*sample).abs())
        .fold(0.0, f32::max);
    if peak <= 1.0 {
        return FLOOR_DB;
    }
    (20.0 * (peak / 32_768.0).log10()).clamp(FLOOR_DB, 0.0)
}

/// True when a partial card may be shown. `None` means no partial has been
/// shown yet, so the first one always goes through.
pub fn partial_due(last_sent: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    match last_sent {
        None => true,
        Some(last_sent) => now.saturating_duration_since(last_sent) >= PARTIAL_INTERVAL,
    }
}

/// The last [`PARTIAL_TAIL_CHARS`] characters of `text`, with a leading
/// ellipsis: `"…the tail"`. Characters, not bytes, so no UTF-8 letter is cut.
pub fn partial_tail(text: &str) -> String {
    let mut chars: Vec<char> = text.chars().rev().take(PARTIAL_TAIL_CHARS).collect();
    chars.reverse();
    format!("…{}", chars.into_iter().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn tone(frequency: f32, amplitude: f32, samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|index| {
                let phase = std::f32::consts::TAU * frequency * index as f32 / 16_000.0;
                (amplitude * phase.sin() * 32767.0) as i16
            })
            .collect()
    }

    fn loudest(bands: &[f32; BANDS]) -> usize {
        bands
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .unwrap()
            .0
    }

    #[test]
    fn a_full_scale_sine_peaks_at_zero_db() {
        let db = chunk_peak_dbfs(&tone(440.0, 1.0, 1600));
        assert!(db > -0.1, "dB = {db}");
        assert_eq!(chunk_peak_dbfs(&[]), FLOOR_DB);
    }

    #[test]
    fn a_quiet_voice_fills_the_meter_and_silence_closes_it() {
        let start = Instant::now();
        let mut meter = LevelMeter::new();
        let loud = meter.push(&tone(440.0, 0.5, 1600), start);
        assert!(loud > 0.99, "level = {loud}");
        let quiet = meter.push(&tone(440.0, 0.02, 1600), start + Duration::from_millis(100));
        assert!(quiet > 0.3, "quiet voice level = {quiet}");

        let mut levels = Vec::new();
        let mut now = start + Duration::from_millis(200);
        for _ in 0..8 {
            levels.push(meter.push(&[0; 1600], now));
            now += Duration::from_millis(100);
        }
        assert!(
            levels.windows(2).all(|pair| pair[1] <= pair[0]),
            "levels = {levels:?}"
        );
        assert_eq!(*levels.last().unwrap(), 0.0, "levels = {levels:?}");
        assert!(meter.bands().iter().all(|band| *band == 0.0));
    }

    #[test]
    fn the_spectrum_puts_tones_in_their_bands() {
        let low = spectrum_db(&tone(300.0, 0.5, 1600));
        let high = spectrum_db(&tone(4000.0, 0.5, 1600));
        assert_eq!(loudest(&low), 3, "low = {low:?}");
        assert_eq!(loudest(&high), 11, "high = {high:?}");
        let silence = spectrum_db(&[0; 1600]);
        assert!(silence.iter().all(|band| *band == BAND_FLOOR_DB));
    }

    #[test]
    fn partial_text_is_throttled_and_keeps_a_character_bounded_tail() {
        let start = Instant::now();
        assert!(partial_due(None, start));
        assert!(!partial_due(
            Some(start),
            start + Duration::from_millis(249)
        ));
        assert!(partial_due(Some(start), start + Duration::from_millis(250)));

        let long = "ş".repeat(100);
        let tail = partial_tail(&long);
        assert_eq!(tail.chars().count(), PARTIAL_TAIL_CHARS + 1);
        assert!(tail.starts_with('…'));
        assert_eq!(partial_tail("short"), "…short");
    }
}
