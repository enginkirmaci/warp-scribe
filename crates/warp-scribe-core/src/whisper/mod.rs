//! The in-process local dictation engine: Whisper Medium via whisper.cpp.
//!
//! The local path implements the same provider seam as ElevenLabs Scribe and
//! never needs an API key or touches the network: `model` pins the one
//! supported ggml file and verifies it, `download` fetches it only when the
//! user asks, `state` is the pure live segmentation gate, `engine` wraps the
//! whisper.cpp context and `provider` exposes the `LiveSession` and batch
//! paths. The model and all audio stay under Warp Scribe's private tree.

pub mod download;
pub mod engine;
pub mod model;
pub mod provider;
pub mod state;

pub use download::{DownloadError, download_model};
pub use model::{
    MAX_MODEL_THREADS, MODEL_FILE, MODEL_ID, MODEL_SHA256, MODEL_SIZE, MODEL_URL, ModelPin,
    ModelState, model_path, model_state, model_state_with_pin, pinned_model, thread_budget,
    verify_model,
};
pub use provider::WhisperProvider;
