//! API-key loading (environment first, then the private key file) and redaction.
//!
//! Warp Scribe resolves the ElevenLabs key in one order:
//!
//! 1. `$ELEVENLABS_API_KEY` in the environment;
//! 2. `~/.warp/scribe/api-key` (`0600` in the `0700` app folder).
//!
//! The old app's `config.toml` `key_file`, `~/.config/omarchy-scribe/api-key`
//! and `~/.config/elevenlabs/api-key` are import sources only; the importer
//! copies the usable key into the new store. The key value is never printed,
//! logged or serialized: `ApiKey`'s `Debug` is redacted and no `Display` exists.
//! Ported from omarchy-scribe's `key.rs` (MIT; see NOTICE).

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::paths::{Env, Paths, prepare_private_file, write_private_atomic};

/// The environment variable holding the key; checked before the key file.
pub const ENV_KEY: &str = "ELEVENLABS_API_KEY";

/// The new key file's name inside `~/.warp/scribe`.
pub const KEY_FILE_NAME: &str = "api-key";

/// A non-empty API key whose value never appears in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into().trim().to_string();
        if value.is_empty() {
            None
        } else {
            Some(Self(value))
        }
    }

    /// The raw value, for the request headers and the redaction pass. Callers
    /// must not log or format the returned string.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiKey(<redacted>)")
    }
}

/// Where the active key came from, for `config check` and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// The process environment (`ELEVENLABS_API_KEY`).
    Env,
    /// The private key file under `~/.warp/scribe`.
    File(PathBuf),
}

impl fmt::Display for KeySource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env => formatter.write_str(ENV_KEY),
            Self::File(path) => write!(formatter, "{}", path.display()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoadedKey {
    pub key: Option<ApiKey>,
    pub source: Option<KeySource>,
    /// Non-fatal problems with a candidate file (unreadable, too-open mode).
    /// Warnings never contain the key.
    pub warnings: Vec<String>,
}

impl LoadedKey {
    pub fn present(&self) -> bool {
        self.key.is_some()
    }

    /// A short source sentence for `config check`, safe to print.
    pub fn source_line(&self) -> Option<String> {
        match (&self.source, &self.key) {
            (Some(KeySource::Env), Some(_)) => Some(format!("{ENV_KEY} (environment)")),
            (Some(KeySource::File(path)), Some(_)) => Some(format!("key file {}", path.display())),
            _ => None,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KeyError {
    #[error("an API key cannot be empty")]
    Empty,
    #[error("cannot write {path}: {message}")]
    Write { path: String, message: String },
}

/// Load the key: `ELEVENLABS_API_KEY` first, then the new key file.
///
/// A missing key is not an error: the result has `key: None`, and the caller
/// reports that no key is configured. A key file with group/other-readable
/// permissions still loads and adds a warning naming the file and mode; its
/// value is never in the warning.
pub fn load(paths: &Paths, env: &Env) -> LoadedKey {
    let mut warnings = Vec::new();

    if let Some(value) = env.get(ENV_KEY)
        && let Some(key) = ApiKey::new(value)
    {
        return LoadedKey {
            key: Some(key),
            source: Some(KeySource::Env),
            warnings,
        };
    }

    match read_key(&paths.key_file) {
        Ok(Some(key)) => {
            warn_if_readable(&paths.key_file, &mut warnings);
            LoadedKey {
                key: Some(key),
                source: Some(KeySource::File(paths.key_file.clone())),
                warnings,
            }
        }
        Ok(None) => LoadedKey::default(),
        Err(error) => {
            warnings.push(format!("{}: {error}", paths.key_file.display()));
            LoadedKey {
                key: None,
                source: None,
                warnings,
            }
        }
    }
}

/// Read a key from one file without exposing its value in errors.
pub fn read_key(path: &Path) -> Result<Option<ApiKey>, std::io::Error> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(ApiKey::new(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Store a key in the new private key file (`0600`, atomic replace).
///
/// The value is trimmed and written with one trailing newline. No error
/// message contains the key.
pub fn store(paths: &Paths, value: &str) -> Result<(), KeyError> {
    let key = ApiKey::new(value).ok_or(KeyError::Empty)?;
    let path = &paths.key_file;
    prepare_private_file(path).map_err(|error| KeyError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    let mut contents = key.expose().as_bytes().to_vec();
    contents.push(b'\n');
    write_private_atomic(path, &contents).map_err(|error| KeyError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}

fn warn_if_readable(path: &Path, warnings: &mut Vec<String>) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(path) {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                warnings.push(format!(
                    "{}: mode {:o} is readable by group/other; use 0600",
                    path.display(),
                    mode & 0o777
                ));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (path, warnings);
}
