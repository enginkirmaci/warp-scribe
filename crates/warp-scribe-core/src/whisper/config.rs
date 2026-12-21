//! Local Whisper inference tunables: selected model, thread count, decoding
//! beam, the short-audio encoder window and the compute device.
//!
//! These come from `Settings` and apply to the next take; the live worker and
//! the batch path snapshot the config when a take starts. The default values
//! preserve the original CPU-only behaviour.

use serde::{Deserialize, Serialize};

use crate::settings::Settings;
use crate::whisper::model::{WhisperModel, thread_budget};

/// Whether this build compiled whisper.cpp with the Vulkan backend. The
/// setting still parses without the feature; the engine then falls back to
/// CPU with a warning instead of failing the take.
pub const VULKAN_AVAILABLE: bool = cfg!(feature = "vulkan");

/// The local inference device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhisperDevice {
    /// Run on the CPU (the default and the most reliable choice).
    #[default]
    Cpu,
    /// Run on a Vulkan device (typically the integrated Intel GPU), falling
    /// back to CPU when the build or the device cannot provide Vulkan.
    Vulkan,
}

impl WhisperDevice {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Vulkan => "vulkan",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "cpu" => Some(Self::Cpu),
            "vulkan" => Some(Self::Vulkan),
            _ => None,
        }
    }
}

impl std::fmt::Display for WhisperDevice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The snapshot of local-engine tunables used for one take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhisperConfig {
    pub model: WhisperModel,
    /// `None` keeps the automatic thread budget (logical CPUs capped at 16).
    pub threads: Option<usize>,
    /// Beam width for final segments; live previews stay at beam 1.
    pub beam: u8,
    /// Shrink the encoder window to the audio length for takes under 30 s.
    pub adaptive_audio_ctx: bool,
    pub device: WhisperDevice,
}

impl Default for WhisperConfig {
    fn default() -> Self {
        Self {
            model: WhisperModel::MediumQ8_0,
            threads: None,
            beam: crate::settings::DEFAULT_WHISPER_BEAM as u8,
            adaptive_audio_ctx: false,
            device: WhisperDevice::Cpu,
        }
    }
}

impl WhisperConfig {
    /// Read the next take's config from a validated settings document.
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            model: settings.whisper_model,
            threads: crate::settings::parse_whisper_threads(&settings.whisper_threads)
                .ok()
                .flatten(),
            beam: settings.whisper_beam.clamp(1, 8) as u8,
            adaptive_audio_ctx: settings.whisper_adaptive_audio_ctx,
            device: settings.whisper_device,
        }
    }

    /// The concrete worker thread count for this config.
    pub fn resolved_threads(&self) -> usize {
        self.threads
            .unwrap_or_else(thread_budget)
            .clamp(1, crate::whisper::MAX_MODEL_THREADS)
    }

    /// True only when Vulkan was requested and this build has the backend.
    pub fn uses_vulkan(&self) -> bool {
        self.device == WhisperDevice::Vulkan && VULKAN_AVAILABLE
    }
}
