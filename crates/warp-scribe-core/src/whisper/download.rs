//! Explicit, resumable-free download of the single pinned Whisper model.
//!
//! Nothing here runs automatically: the settings/onboarding download action
//! calls [`download_model`]. The bytes go to a private `<file>.part` under the
//! model directory while the status reports progress from that file's size;
//! after the stream ends the size and SHA-256 must match the pin and only then
//! is the file renamed into place atomically. Any failure removes the partial
//! file and leaves an existing verified model untouched.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::whisper::model::{
    ModelPin, ensure_models_dir, model_path, part_path, pinned_model, verify_model,
};

/// Why an explicit model download failed. No sentence contains a key or
/// transcript; the model download never touches either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    Io(String),
    Http(String),
    Status(u16),
    Length { expected: u64, actual: u64 },
    Checksum,
}

impl fmt::Display for DownloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(
                formatter,
                "cannot write the Whisper Medium model: {message}"
            ),
            Self::Http(message) => write!(
                formatter,
                "cannot download the Whisper Medium model: {message}"
            ),
            Self::Status(status) => write!(
                formatter,
                "the Whisper Medium model download was refused (HTTP {status}); try again"
            ),
            Self::Length { expected, actual } => write!(
                formatter,
                "the Whisper Medium model download ended at {actual} bytes, expected {expected}; try again"
            ),
            Self::Checksum => formatter.write_str(
                "the downloaded Whisper Medium model failed its checksum; the partial file was removed",
            ),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Download the pinned model into `models_dir` on explicit request.
pub async fn download_model(models_dir: &Path, pin: &ModelPin) -> Result<PathBuf, DownloadError> {
    if let Ok(path) = verify_model(models_dir, pin) {
        return Ok(path);
    }
    ensure_models_dir(models_dir).map_err(|error| DownloadError::Io(error.to_string()))?;

    crate::provider::scribe::install_crypto_provider();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .user_agent(format!("warp-scribe/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| DownloadError::Http(error.to_string()))?;

    let part = part_path(models_dir, pin);
    let final_path = model_path(models_dir, pin);
    if part.exists() {
        // Restart a previous partial attempt from the beginning; `.part` is
        // never trusted as complete without the checksum.
        let _ = std::fs::remove_file(&part);
    }
    crate::paths::prepare_private_file(&part)
        .map_err(|error| DownloadError::Io(error.to_string()))?;

    let cleanup = |part: &Path| {
        let _ = std::fs::remove_file(part);
    };

    let mut response = match client.get(&pin.url).send().await {
        Ok(response) => response,
        Err(error) => {
            cleanup(&part);
            return Err(DownloadError::Http(error.to_string()));
        }
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        cleanup(&part);
        return Err(DownloadError::Status(status));
    }
    if let Some(length) = response.content_length()
        && length != pin.size
    {
        cleanup(&part);
        return Err(DownloadError::Length {
            expected: pin.size,
            actual: length,
        });
    }

    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&part)
        .await
    {
        Ok(file) => file,
        Err(error) => {
            cleanup(&part);
            return Err(DownloadError::Io(error.to_string()));
        }
    };

    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let result: Result<(), DownloadError> = async {
        loop {
            let chunk = response
                .chunk()
                .await
                .map_err(|error| DownloadError::Http(error.to_string()))?;
            let Some(chunk) = chunk else {
                break;
            };
            written = written.saturating_add(chunk.len() as u64);
            if written > pin.size {
                return Err(DownloadError::Length {
                    expected: pin.size,
                    actual: written,
                });
            }
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|error| DownloadError::Io(error.to_string()))?;
        }
        file.flush()
            .await
            .map_err(|error| DownloadError::Io(error.to_string()))?;
        file.sync_all()
            .await
            .map_err(|error| DownloadError::Io(error.to_string()))?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(error) = result {
        cleanup(&part);
        return Err(error);
    }

    if written != pin.size {
        cleanup(&part);
        return Err(DownloadError::Length {
            expected: pin.size,
            actual: written,
        });
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    if !hex.eq_ignore_ascii_case(&pin.sha256) {
        cleanup(&part);
        return Err(DownloadError::Checksum);
    }

    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    if let Err(error) = std::fs::rename(&part, &final_path) {
        cleanup(&part);
        return Err(DownloadError::Io(error.to_string()));
    }
    #[cfg(windows)]
    {
        let _ = crate::paths::tighten_private_file(&final_path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&final_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(final_path)
}

/// Synchronous wrapper for the app's blocking panel/service seam: builds a
/// private runtime and downloads the production pin, or the supplied pin.
pub fn download_model_blocking(models_dir: &Path) -> Result<PathBuf, DownloadError> {
    let pin = pinned_model();
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(download_model(models_dir, &pin)),
        Err(error) => Err(DownloadError::Http(format!(
            "cannot start the download runtime: {error}"
        ))),
    }
}
