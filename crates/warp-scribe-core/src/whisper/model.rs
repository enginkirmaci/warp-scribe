//! The pinned Whisper Medium q8_0 model: identity, status and verification.
//!
//! Only one file is supported: `ggml-medium-q8_0.bin` from whisper.cpp's
//! official Hugging Face repository. Its size and SHA-256 are compiled in;
//! an unverified or short file is never loaded. Checking the checksum is
//! cached per process keyed by path, size and modification time so status
//! polling does not re-read the ~0.8 GB file on every frame.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

/// The status/history model identifier for the local engine.
pub const MODEL_ID: &str = "whisper-medium";
/// The single pinned file name under `~/.warp/scribe/models`.
pub const MODEL_FILE: &str = "ggml-medium-q8_0.bin";
/// The official whisper.cpp ggml medium q8_0 file.
pub const MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-medium-q8_0.bin";
/// The pinned byte length of `ggml-medium-q8_0.bin`.
pub const MODEL_SIZE: u64 = 823_369_779;
/// The pinned SHA-256 of `ggml-medium-q8_0.bin`.
pub const MODEL_SHA256: &str = "42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502";
/// The automatic CPU thread budget cap for inference.
pub const MAX_MODEL_THREADS: usize = 16;

/// The pinned model description. Tests and alternate local HTTP servers build
/// one with their own URL/name/size/hash; production always uses
/// [`pinned_model`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPin {
    pub url: String,
    pub file_name: String,
    pub size: u64,
    pub sha256: String,
}

impl ModelPin {
    /// The production pin: one ggml medium q8_0 file.
    pub fn medium_q8_0() -> Self {
        Self {
            url: MODEL_URL.to_string(),
            file_name: MODEL_FILE.to_string(),
            size: MODEL_SIZE,
            sha256: MODEL_SHA256.to_string(),
        }
    }
}

/// The production model pin.
pub fn pinned_model() -> ModelPin {
    ModelPin::medium_q8_0()
}

/// The verified/missing/downloading state of the local model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelState {
    /// No model and no partial download are present.
    Missing,
    /// An explicit download is in progress: the `.part` file exists.
    Downloading { downloaded: u64, total: u64 },
    /// The pinned model file exists and matches the size and SHA-256.
    Ready { path: PathBuf, size: u64 },
    /// A file exists but is not the pinned model (wrong size/checksum).
    Invalid { path: PathBuf, reason: String },
}

impl ModelState {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// The model path when a usable file is present.
    pub fn ready_path(&self) -> Option<&Path> {
        match self {
            Self::Ready { path, .. } => Some(path),
            _ => None,
        }
    }
}

/// The final implied path of the pinned model.
pub fn model_path(models_dir: &Path, pin: &ModelPin) -> PathBuf {
    models_dir.join(&pin.file_name)
}

/// The in-progress download path (`<file>.part`).
pub fn part_path(models_dir: &Path, pin: &ModelPin) -> PathBuf {
    models_dir.join(format!("{}.part", pin.file_name))
}

/// Inspect the model directory without downloading anything. The checksum is
/// verified (and cached per process) for an existing final file.
pub fn model_state_with_pin(models_dir: &Path, pin: &ModelPin) -> ModelState {
    let path = model_path(models_dir, pin);
    let mut final_invalid: Option<ModelState> = None;
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {
            if metadata.len() != pin.size {
                final_invalid = Some(ModelState::Invalid {
                    path: path.clone(),
                    reason: format!(
                        "model file is {} bytes, expected {} bytes",
                        metadata.len(),
                        pin.size
                    ),
                });
            } else {
                match verify_file(&path, pin) {
                    Ok(()) => {
                        return ModelState::Ready {
                            path,
                            size: pin.size,
                        };
                    }
                    Err(reason) => {
                        final_invalid = Some(ModelState::Invalid {
                            path: path.clone(),
                            reason,
                        });
                    }
                }
            }
        }
        Ok(_) => {
            final_invalid = Some(ModelState::Invalid {
                path: path.clone(),
                reason: "the model path is not a regular file".to_string(),
            });
        }
        Err(_) => {}
    }

    // A `.part` means an explicit download is (or was interrupted) writing a
    // replacement, including over an invalid/tampered final file; report that
    // progress instead of hiding it behind the old Invalid state.
    let part = part_path(models_dir, pin);
    match fs::metadata(&part) {
        Ok(metadata) if metadata.is_file() => {
            if metadata.len() > pin.size {
                ModelState::Invalid {
                    path: part,
                    reason: format!(
                        "partial download is {} bytes, larger than the expected {}",
                        metadata.len(),
                        pin.size
                    ),
                }
            } else {
                ModelState::Downloading {
                    downloaded: metadata.len(),
                    total: pin.size,
                }
            }
        }
        _ => final_invalid.unwrap_or(ModelState::Missing),
    }
}

/// The production model status in `models_dir`.
pub fn model_state(models_dir: &Path) -> ModelState {
    model_state_with_pin(models_dir, &pinned_model())
}

/// Verify the final model file's size and checksum, returning its path.
pub fn verify_model(models_dir: &Path, pin: &ModelPin) -> Result<PathBuf, String> {
    let path = model_path(models_dir, pin);
    verify_file(&path, pin)?;
    Ok(path)
}

/// Verify one model file's size and SHA-256 against `pin`.
pub fn verify_file(path: &Path, pin: &ModelPin) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("cannot read the model file {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("the model path {} is not a file", path.display()));
    }
    if metadata.len() != pin.size {
        return Err(format!(
            "model file is {} bytes, expected {} bytes",
            metadata.len(),
            pin.size
        ));
    }
    let stamp = file_stamp(path, &metadata);
    if let Some(cached) = cache_get(&cache_key(path, stamp)) {
        return cached;
    }
    let result = hash_file(path).and_then(|digest| {
        if digest.eq_ignore_ascii_case(&pin.sha256) {
            Ok(())
        } else {
            Err("model checksum does not match the pinned ggml-medium-q8_0 file".to_string())
        }
    });
    cache_put(cache_key(path, stamp), result.clone());
    result
}

type Stamp = (u64, u128);
type CacheKey = (PathBuf, u64, u128);

fn file_stamp(path: &Path, metadata: &fs::Metadata) -> Stamp {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let _ = path;
    (metadata.len(), modified)
}

fn cache_key(path: &Path, stamp: Stamp) -> CacheKey {
    (path.to_path_buf(), stamp.0, stamp.1)
}

fn cache() -> &'static Mutex<HashMap<CacheKey, Result<(), String>>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Result<(), String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &CacheKey) -> Option<Result<(), String>> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .cloned()
}

fn cache_put(key: CacheKey, result: Result<(), String>) {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, result);
}

/// Clear the process-local checksum cache (tests that rewrite a model file).
pub fn clear_verify_cache() {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("cannot open the model file {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read the model file {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// The automatic CPU inference thread budget: all logical CPUs, capped at
/// [`MAX_MODEL_THREADS`], never zero. It is not a user setting.
pub fn thread_budget() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .clamp(1, MAX_MODEL_THREADS)
}

/// Ensure the private model directory exists.
pub(crate) fn ensure_models_dir(models_dir: &Path) -> io::Result<()> {
    crate::paths::ensure_private_dir(models_dir)
}
