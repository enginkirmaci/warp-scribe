//! The pure live segmentation state machine for the local Whisper engine.
//!
//! It consumes the existing 16 kHz mono 100 ms chunk stream and emits either a
//! preview snapshot (the last 8 seconds of the current buffer every 5 seconds
//! of audio) or a final segment. All values follow the accepted local-engine
//! defaults: trailing silence 0.6 s at RMS < 0.01 with a 1.0 s buffer and at
//! least 0.35 s of speech, a 25 s longest segment, and no overlap. Audio from
//! a segment that ends without passing the speech gate is discarded so a
//! silent take never grows the buffer without bound.

use crate::audio::{CHUNK_SAMPLES, SAMPLE_RATE};

/// The RMS threshold (on -1.0..=1.0 samples) below which a 100 ms frame counts
/// as silence.
pub const SILENCE_RMS_THRESHOLD: f32 = 0.01;
/// Trailing silence needed before an utterance is final.
pub const SILENCE_SECS: f64 = 0.6;
/// The minimum buffered audio needed before a silence final is considered.
pub const MIN_BUFFER_SECS: f64 = 1.0;
/// The minimum speech in a segment for it to be transcribed.
pub const MIN_SPEECH_SECS: f64 = 0.35;
/// The longest segment before it is forced final.
pub const MAX_SEGMENT_SECS: f64 = 25.0;
/// Audio cadence for a live preview.
pub const PREVIEW_INTERVAL_SECS: f64 = 5.0;
/// The trailing audio window a preview transcribes.
pub const PREVIEW_WINDOW_SECS: f64 = 8.0;
/// The minimum buffered audio for `stop_and_drain` to flush a final.
pub const FLUSH_MIN_SECS: f64 = 0.5;

const FRAME_SAMPLES: usize = CHUNK_SAMPLES;
const FRAMES_PER_SEC: f64 = SAMPLE_RATE as f64 / FRAME_SAMPLES as f64;
const SILENCE_FRAMES: usize = 6;
const MIN_BUFFER_FRAMES: usize = 10;
const MIN_SPEECH_FRAMES: usize = 4;
const MAX_SEGMENT_FRAMES: usize = 250;
const PREVIEW_INTERVAL_FRAMES: usize = 50;
const PREVIEW_WINDOW_SAMPLES: usize = 8 * SAMPLE_RATE as usize;
const FLUSH_MIN_SAMPLES: usize = 8_000;

/// One action produced by pushing audio into [`LiveGate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveAction {
    /// A preview over the last up-to-8-second window. Preview text only
    /// updates the active segment/overlay and never enters the transcript.
    Preview(Vec<i16>),
    /// A final segment to transcribe, inject and clear from the buffer.
    Final(Vec<i16>),
}

/// The RMS of one frame of 16-bit mono PCM on the -1.0..=1.0 scale.
pub fn frame_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|sample| {
            let value = *sample as f64 / 32768.0;
            value * value
        })
        .sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// True when a frame is below the silence threshold.
pub fn is_silent(samples: &[i16]) -> bool {
    frame_rms(samples) < SILENCE_RMS_THRESHOLD
}

/// The live segmentation gate. Feed it audio in any chunk size; the 100 ms
/// alignment is kept internally.
#[derive(Debug, Clone)]
pub struct LiveGate {
    buffer: Vec<i16>,
    /// Number of complete 100 ms frames at the front of `buffer` already
    /// classified.
    processed_frames: usize,
    /// Complete frames classified since the current segment started.
    segment_frames: usize,
    /// Voiced 100 ms frames in the current segment.
    speech_frames: usize,
    /// Consecutive silent frames at the end of the current segment.
    silence_run: usize,
    /// Complete frames since the last preview or segment reset.
    frames_since_preview: usize,
}

impl Default for LiveGate {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveGate {
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            processed_frames: 0,
            segment_frames: 0,
            speech_frames: 0,
            silence_run: 0,
            frames_since_preview: 0,
        }
    }

    /// Number of samples currently buffered (including an incomplete frame).
    pub fn buffered_samples(&self) -> usize {
        self.buffer.len()
    }

    /// Push PCM16 samples and return the actions they trigger, in order.
    pub fn push(&mut self, samples: &[i16]) -> Vec<LiveAction> {
        self.buffer.extend_from_slice(samples);
        let mut actions = Vec::new();
        while self.buffer.len() >= (self.processed_frames + 1) * FRAME_SAMPLES {
            let frame_start = self.processed_frames * FRAME_SAMPLES;
            let frame = &self.buffer[frame_start..frame_start + FRAME_SAMPLES];
            let silent = is_silent(frame);
            self.processed_frames += 1;
            self.segment_frames += 1;
            if silent {
                self.silence_run += 1;
            } else {
                self.silence_run = 0;
                self.speech_frames += 1;
            }
            self.frames_since_preview += 1;

            let maxed = self.segment_frames >= MAX_SEGMENT_FRAMES;
            let silence_final =
                self.segment_frames >= MIN_BUFFER_FRAMES && self.silence_run >= SILENCE_FRAMES;
            if maxed || silence_final {
                if self.speech_frames >= MIN_SPEECH_FRAMES {
                    let cut = self.processed_frames * FRAME_SAMPLES;
                    let audio: Vec<i16> = self.buffer.drain(..cut).collect();
                    actions.push(LiveAction::Final(audio));
                } else {
                    // Silence or a blip under the speech gate: discard the
                    // buffered audio so it cannot grow without bound.
                    let cut = self.processed_frames * FRAME_SAMPLES;
                    self.buffer.drain(..cut);
                }
                self.reset_segment();
                continue;
            }

            if self.speech_frames > 0 && self.frames_since_preview >= PREVIEW_INTERVAL_FRAMES {
                let processed_samples = self.processed_frames * FRAME_SAMPLES;
                let window_start = processed_samples.saturating_sub(PREVIEW_WINDOW_SAMPLES);
                actions.push(LiveAction::Preview(
                    self.buffer[window_start..processed_samples].to_vec(),
                ));
                self.frames_since_preview = 0;
            }
        }
        actions
    }

    /// Flush the remaining buffer on `stop_and_drain`: emit a final only when
    /// at least 0.5 s is buffered and the speech gate passed. Either way the
    /// buffer is cleared for the next take.
    pub fn flush(&mut self) -> Option<Vec<i16>> {
        let buffered = self.buffer.len();
        let passed = buffered >= FLUSH_MIN_SAMPLES && self.speech_frames >= MIN_SPEECH_FRAMES;
        let audio: Vec<i16> = if passed {
            std::mem::take(&mut self.buffer)
        } else {
            self.buffer.clear();
            Vec::new()
        };
        self.reset_segment();
        passed.then_some(audio)
    }

    /// The number of voiced 100 ms frames in the current segment.
    pub fn speech_frames(&self) -> usize {
        self.speech_frames
    }

    fn reset_segment(&mut self) {
        self.processed_frames = 0;
        self.segment_frames = 0;
        self.speech_frames = 0;
        self.silence_run = 0;
        self.frames_since_preview = 0;
    }
}

/// Normalize transcript text to context words: lowercase, keep letters and
/// digits only, split on everything else, and keep the last `limit` words.
pub fn context_words(text: &str, limit: usize) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() {
            for lower in character.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    if words.len() > limit {
        words.split_off(words.len() - limit)
    } else {
        words
    }
}

/// The Whisper initial prompt: the configured keyterms plus the last 30
/// normalized context words. Empty pieces are omitted; no transcript is
/// added on top of those context words.
pub fn build_prompt(keyterms: &[String], context: &[String]) -> String {
    let mut pieces: Vec<&str> = Vec::new();
    for term in keyterms {
        let term = term.trim();
        if !term.is_empty() {
            pieces.push(term);
        }
    }
    for word in context {
        let word = word.trim();
        if !word.is_empty() {
            pieces.push(word);
        }
    }
    pieces.join(" ")
}

/// The seconds represented by a whole number of 100 ms frames.
pub fn frames_to_secs(frames: usize) -> f64 {
    frames as f64 / FRAMES_PER_SEC
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, amplitude: f32) -> Vec<i16> {
        let samples = frames * FRAME_SAMPLES;
        (0..samples)
            .map(|index| {
                let phase =
                    (index as f32) * 220.0 * 2.0 * std::f32::consts::PI / SAMPLE_RATE as f32;
                (phase.sin() * amplitude * 32767.0) as i16
            })
            .collect()
    }

    fn collect(actions: Vec<LiveAction>) -> (Vec<Vec<i16>>, Vec<Vec<i16>>) {
        let mut previews = Vec::new();
        let mut finals = Vec::new();
        for action in actions {
            match action {
                LiveAction::Preview(audio) => previews.push(audio),
                LiveAction::Final(audio) => finals.push(audio),
            }
        }
        (previews, finals)
    }

    #[test]
    fn trailing_silence_finishes_speech_after_the_gate() {
        let mut gate = LiveGate::new();
        let (_, finals) = collect(gate.push(&tone(10, 0.1)));
        assert!(finals.is_empty(), "1.0 s of speech keeps buffering");
        let (_, finals) = collect(gate.push(&tone(5, 0.0)));
        assert!(finals.is_empty(), "0.5 s of silence is not enough");
        let (_, finals) = collect(gate.push(&tone(1, 0.0)));
        assert_eq!(finals.len(), 1, "0.6 s of trailing silence finalizes");
        assert_eq!(finals[0].len(), 16 * FRAME_SAMPLES);
        assert_eq!(gate.buffered_samples(), 0);
    }

    #[test]
    fn silence_and_short_blips_produce_no_final_and_do_not_grow() {
        let mut gate = LiveGate::new();
        let (_, finals) = collect(gate.push(&tone(240, 0.0)));
        assert!(finals.is_empty());
        assert_eq!(gate.buffered_samples(), 0, "silent audio is discarded");

        let mut gate = LiveGate::new();
        let (_, finals) = collect(gate.push(&tone(2, 0.2)));
        let (_, more) = collect(gate.push(&tone(10, 0.0)));
        assert!(
            finals.is_empty() && more.is_empty(),
            "0.2 s < 0.35 s speech"
        );
        assert!(
            gate.buffered_samples() < MIN_BUFFER_FRAMES * FRAME_SAMPLES,
            "discarding keeps the buffer under one second"
        );
    }

    #[test]
    fn the_speech_gate_needs_four_voiced_frames() {
        let mut gate = LiveGate::new();
        let (_, finals) = collect(gate.push(&tone(3, 0.2)));
        assert!(finals.is_empty());
        let (_, finals) = collect(gate.push(&tone(9, 0.0)));
        assert!(finals.is_empty(), "0.3 s of speech is under the gate");
        assert_eq!(gate.speech_frames(), 0, "the segment was discarded");

        let mut gate = LiveGate::new();
        gate.push(&tone(4, 0.2));
        let (_, finals) = collect(gate.push(&tone(10, 0.0)));
        assert_eq!(finals.len(), 1, "0.4 s passes the 0.35 s gate");
    }

    #[test]
    fn continuous_speech_is_forced_final_at_twenty_five_seconds() {
        let mut gate = LiveGate::new();
        let (_, finals) = collect(gate.push(&tone(240, 0.2)));
        assert!(finals.is_empty(), "24 s stays open");
        let (_, finals) = collect(gate.push(&tone(15, 0.2)));
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].len(), MAX_SEGMENT_FRAMES * FRAME_SAMPLES);
        assert_eq!(
            gate.buffered_samples(),
            5 * FRAME_SAMPLES,
            "the extra 0.5 s stays buffered"
        );
    }

    #[test]
    fn previews_follow_the_five_second_cadence_and_use_the_last_eight_seconds() {
        let mut gate = LiveGate::new();
        let (previews, finals) = collect(gate.push(&tone(45, 0.2)));
        assert!(previews.is_empty() && finals.is_empty());
        let (previews, _) = collect(gate.push(&tone(5, 0.2)));
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].len(), 5 * SAMPLE_RATE as usize);
        let (previews, _) = collect(gate.push(&tone(50, 0.2)));
        assert_eq!(previews.len(), 1);
        assert_eq!(
            previews[0].len(),
            8 * SAMPLE_RATE as usize,
            "the last 8 seconds"
        );
    }

    #[test]
    fn previews_do_not_clear_the_buffer_or_replace_finals() {
        let mut gate = LiveGate::new();
        gate.push(&tone(50, 0.2));
        let (_, finals) = collect(gate.push(&tone(50, 0.2)));
        assert!(finals.is_empty(), "10 s of speech is still one segment");
        let (_, finals) = collect(gate.push(&tone(6, 0.0)));
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].len(), 106 * FRAME_SAMPLES);
    }

    #[test]
    fn flush_writes_a_tail_only_with_enough_audio_and_speech() {
        let mut gate = LiveGate::new();
        gate.push(&tone(5, 0.2));
        let tail = gate
            .flush()
            .expect("0.5 s with 0.5 s speech passes the gate");
        assert_eq!(tail.len(), 5 * FRAME_SAMPLES);
        assert_eq!(gate.buffered_samples(), 0);

        let mut gate = LiveGate::new();
        gate.push(&tone(4, 0.2));
        assert!(gate.flush().is_none(), "under 0.5 s is not flushed");

        let mut gate = LiveGate::new();
        gate.push(&tone(2, 0.2));
        gate.push(&tone(4, 0.0));
        assert!(gate.flush().is_none(), "under 0.35 s speech is not flushed");
        assert_eq!(gate.buffered_samples(), 0);
    }

    #[test]
    fn previews_need_speech() {
        let mut gate = LiveGate::new();
        let (previews, finals) = collect(gate.push(&tone(100, 0.0)));
        assert!(previews.is_empty() && finals.is_empty());
    }

    #[test]
    fn chunks_can_arrive_in_arbitrary_sizes() {
        let mut gate = LiveGate::new();
        let mut audio = tone(10, 0.2);
        audio.extend(tone(6, 0.0));
        let mut actions = Vec::new();
        for piece in audio.chunks(337) {
            actions.extend(gate.push(piece));
        }
        let (_, finals) = collect(actions);
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].len(), 16 * FRAME_SAMPLES);
    }

    #[test]
    fn context_words_are_lowercase_alphanumeric_and_tail_limited() {
        let text = "Merhaba, dünya! 42 Rust/Warp-Scribe sesli dikte test ediyor.";
        let words = context_words(text, 30);
        assert!(words.contains(&"merhaba".to_string()));
        assert!(words.contains(&"dünya".to_string()));
        assert!(words.contains(&"42".to_string()));
        assert!(words.contains(&"warp".to_string()));
        let long: String = (0..40).map(|index| format!("kelime{index} ")).collect();
        let tail = context_words(&long, 30);
        assert_eq!(tail.len(), 30);
        assert_eq!(tail[0], "kelime10");
        assert_eq!(tail[29], "kelime39");
    }

    #[test]
    fn prompt_is_keyterms_then_context_words() {
        let keyterms = vec!["ElevenLabs".to_string(), "Warp Scribe".to_string()];
        let context = vec!["merhaba".to_string(), "dunya".to_string()];
        assert_eq!(
            build_prompt(&keyterms, &context),
            "ElevenLabs Warp Scribe merhaba dunya"
        );
        assert_eq!(build_prompt(&[], &[]), "");
    }

    #[test]
    fn rms_threshold_matches_the_documented_value() {
        assert!(is_silent(&vec![0; FRAME_SAMPLES]));
        let quiet: Vec<i16> = vec![100; FRAME_SAMPLES];
        assert!(is_silent(&quiet), "0.003 RMS is silent");
        let speech: Vec<i16> = vec![1000; FRAME_SAMPLES];
        assert!(
            !is_silent(&speech),
            "{:.4} RMS is speech",
            frame_rms(&speech)
        );
        assert!((frame_rms(&vec![1638; 10]) - 0.05).abs() < 0.01);
        assert_eq!(frames_to_secs(10), 1.0);
    }
}
