//! The whisper.cpp (ggml) inference wrapper behind a small testable trait.
//!
//! One loaded `WhisperEngine` owns one `WhisperState`; all calls are
//! sequential on the single local worker thread. Parameters follow the
//! accepted local defaults: beam 5 for finals (beam 1 for previews),
//! temperature 0 with no temperature fallback, no previous-transcript
//! conditioning (`no_context`, whisper.cpp's condition_on_previous_text off),
//! the configured language or detection when `auto`, and the keyterm/context
//! initial prompt. CPU only; the thread budget is automatic.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    install_logging_hooks,
};

/// One inference request above the engine trait.
#[derive(Debug, Clone)]
pub struct TranscribeRequest {
    pub prompt: String,
    /// `None` / `auto` lets Whisper detect; a 2-3 letter code pins the language.
    pub language: Option<String>,
    pub beam_size: i32,
    pub threads: usize,
}

impl TranscribeRequest {
    pub fn new(language: Option<String>, beam_size: i32, threads: usize) -> Self {
        Self {
            prompt: String::new(),
            language,
            beam_size,
            threads,
        }
    }
}

/// A local transcription engine usable by the live worker and the batch path.
pub trait LocalEngine: Send {
    /// Transcribe mono 16 kHz f32 samples on the -1.0..=1.0 scale.
    fn transcribe(&mut self, audio: &[f32], request: &TranscribeRequest) -> Result<String, String>;
}

/// The production whisper.cpp engine.
pub struct WhisperEngine {
    /// Kept alive beside the state so the loaded context can be shared.
    _context: Arc<WhisperContext>,
    state: WhisperState,
}

impl WhisperEngine {
    /// Load the verified ggml model once. Logging hooks silence whisper.cpp's
    /// stderr output, so no transcript or prompt text can reach a log.
    pub fn load(path: &Path, _threads: usize) -> Result<Self, String> {
        let context = Arc::new(load_context(path)?);
        Self::from_context(context)
    }

    fn from_context(context: Arc<WhisperContext>) -> Result<Self, String> {
        let state = context
            .create_state()
            .map_err(|error| format!("cannot create the Whisper engine state: {error}"))?;
        Ok(Self {
            _context: context,
            state,
        })
    }
}

fn load_context(path: &Path) -> Result<WhisperContext, String> {
    install_logging_hooks();
    let mut parameters = WhisperContextParameters::new();
    parameters.use_gpu(false);
    WhisperContext::new_with_params(path, parameters).map_err(|error| {
        let message = format!("cannot load the Whisper Medium model: {error}");
        tracing::warn!("local Whisper model load failed: {message}");
        message
    })
}

fn model_stamp(path: &Path) -> Option<(u64, u128)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    Some((metadata.len(), modified))
}

/// Keeps the loaded whisper.cpp context (the ~0.8 GB weights) for the lifetime
/// of one provider, so consecutive takes do not reload the file; each take
/// still gets its own fresh state. The cache follows the file's size/mtime if
/// the pinned model is replaced.
pub struct ModelCache {
    inner: Mutex<Option<(PathBuf, u64, u128, Arc<WhisperContext>)>>,
}

impl Default for ModelCache {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ModelCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ModelCache")
    }
}

impl ModelCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    /// Return an engine state for `path`, reusing the loaded context when the
    /// file identity is unchanged.
    pub fn load_engine(
        &self,
        path: &Path,
        _threads: usize,
    ) -> Result<Box<dyn LocalEngine>, String> {
        let stamp = model_stamp(path)
            .ok_or_else(|| format!("cannot read the Whisper Medium model {}", path.display()))?;
        let context = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let reuse = guard.as_ref().is_some_and(|(cached, size, modified, _)| {
                cached == path && *size == stamp.0 && *modified == stamp.1
            });
            if reuse {
                Arc::clone(&guard.as_ref().expect("cache entry exists").3)
            } else {
                tracing::info!("loading the local Whisper Medium model");
                let started = Instant::now();
                let context = Arc::new(load_context(path)?);
                tracing::info!(
                    "loaded the local Whisper Medium model in {:.2}s",
                    started.elapsed().as_secs_f64()
                );
                *guard = Some((path.to_path_buf(), stamp.0, stamp.1, Arc::clone(&context)));
                context
            }
        };
        WhisperEngine::from_context(context).map(|engine| Box::new(engine) as Box<dyn LocalEngine>)
    }
}

/// Convert PCM16 mono samples to the -1.0..=1.0 f32 input whisper.cpp wants.
pub fn samples_to_f32(samples: &[i16]) -> Vec<f32> {
    samples
        .iter()
        .map(|sample| *sample as f32 / 32768.0)
        .collect()
}

impl LocalEngine for WhisperEngine {
    fn transcribe(&mut self, audio: &[f32], request: &TranscribeRequest) -> Result<String, String> {
        if audio.is_empty() {
            return Ok(String::new());
        }
        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: request.beam_size.max(1),
            patience: -1.0,
        });
        params.set_n_threads(request.threads.max(1) as i32);
        // temperature=0 with no temperature fallback; no previous-transcript
        // conditioning and no timestamps for clean dictation text.
        params.set_temperature(0.0);
        params.set_temperature_inc(0.0);
        params.set_no_context(true);
        params.set_no_timestamps(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        params.set_translate(false);
        let prompt: String = request
            .prompt
            .chars()
            .filter(|character| *character != '\0')
            .collect();
        if !prompt.trim().is_empty() {
            params.set_initial_prompt(prompt.trim());
        }
        match language_setting(request.language.as_deref()) {
            LanguageSetting::Auto => {
                // whisper.cpp treats `detect_language = true` as a
                // detect-only pass: whisper_full returns after detection and
                // decodes nothing. With detect_language false, a null or
                // "auto" language detects the language and then transcribes
                // with it in the same call.
                params.set_language(Some("auto"));
                params.set_detect_language(false);
            }
            LanguageSetting::Fixed(code) => {
                params.set_language(Some(code));
                params.set_detect_language(false);
            }
        }
        // No abort callback: whisper-rs 0.16's safe callback wrapper stores
        // the closure behind a fat/double Box that the C trampoline casts to
        // the concrete closure type (UB that can spuriously abort an encode).
        // Cancel/close only detaches the worker; a running inference finishes
        // and the thread exits, so correctness never depends on aborting it.
        self.state.full(params, audio).map_err(|error| {
            let message =
                format!("the local Whisper engine could not transcribe the audio: {error}");
            tracing::warn!("local Whisper inference failed: {message}");
            message
        })?;

        let mut text = String::new();
        for segment in self.state.as_iter() {
            let piece = segment.to_str_lossy().map_err(|error| {
                let message = format!("the local Whisper engine returned invalid text: {error}");
                tracing::warn!("local Whisper output could not be read: {message}");
                message
            })?;
            let piece = piece.trim();
            if piece.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(piece);
        }
        Ok(text)
    }
}

/// The effective language for one request: `None`, empty or `auto` lets
/// Whisper detect it; a fixed code pins it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LanguageSetting<'a> {
    Auto,
    Fixed(&'a str),
}

fn language_setting(language: Option<&str>) -> LanguageSetting<'_> {
    match language {
        Some(code) if !code.is_empty() && !code.eq_ignore_ascii_case("auto") => {
            LanguageSetting::Fixed(code)
        }
        _ => LanguageSetting::Auto,
    }
}

#[cfg(test)]
mod tests {
    use super::{LanguageSetting, language_setting};

    #[test]
    fn auto_and_empty_languages_detect_and_fixed_codes_pin() {
        assert_eq!(language_setting(None), LanguageSetting::Auto);
        assert_eq!(language_setting(Some("")), LanguageSetting::Auto);
        assert_eq!(language_setting(Some("auto")), LanguageSetting::Auto);
        assert_eq!(language_setting(Some("AUTO")), LanguageSetting::Auto);
        assert_eq!(language_setting(Some("tr")), LanguageSetting::Fixed("tr"));
        assert_eq!(language_setting(Some("en")), LanguageSetting::Fixed("en"));
    }
}
