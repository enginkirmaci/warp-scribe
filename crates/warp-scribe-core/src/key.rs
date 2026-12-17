//! API-key loading (environment first, then the private key file) and redaction.
//!
//! Warp Scribe resolves the ElevenLabs key in one order:
//!
//! 1. `$ELEVENLABS_API_KEY` in the environment;
//! 2. `~/.warp/scribe/api-key` (`0600` in the `0700` app folder).
//!
//! The old app's key files are never read. The key value is never printed,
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
///
/// On Windows the file is a DPAPI current-user blob written by [`store`]; a
/// plaintext or corrupted file is refused without echoing its contents.
#[cfg(unix)]
pub fn read_key(path: &Path) -> Result<Option<ApiKey>, std::io::Error> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(ApiKey::new(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Read a DPAPI-protected key without exposing its value in errors.
#[cfg(windows)]
pub fn read_key(path: &Path) -> Result<Option<ApiKey>, std::io::Error> {
    match fs::read(path) {
        Ok(value) => {
            let plaintext = crate::windows_support::unprotect_secret(&value)?;
            let text = String::from_utf8(plaintext).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the protected API key is not valid UTF-8",
                )
            })?;
            Ok(ApiKey::new(text))
        }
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
    let mut contents = key.expose().as_bytes().to_vec();
    contents.push(b'\n');
    // Protect the secret before touching the key path so a protection failure
    // never leaves an empty placeholder or a plaintext file behind.
    #[cfg(windows)]
    let contents =
        crate::windows_support::protect_secret(&contents).map_err(|error| KeyError::Write {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
    prepare_private_file(path).map_err(|error| KeyError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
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
    #[cfg(windows)]
    if path.exists() && !crate::windows_support::has_owner_only_acl(path, false) {
        warnings.push(format!(
            "{}: the ACL is not owner-only; re-save the key",
            path.display()
        ));
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (path, warnings);
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::windows_support::{SECRET_MAGIC, has_owner_only_acl, set_acl_sddl_for_test};

    const FAKE_KEY: &str = "fake-windows-dpapi-key-not-real";

    fn scratch() -> (tempfile::TempDir, Paths, Env) {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new([("HOME", home.path().to_string_lossy().into_owned())]);
        let paths = Paths::discover(&env).unwrap();
        (home, paths, env)
    }

    #[test]
    fn store_round_trips_through_dpapi_with_private_acls_and_no_plaintext() {
        let (_home, paths, env) = scratch();
        store(&paths, FAKE_KEY).unwrap();

        assert!(
            has_owner_only_acl(&paths.key_file, false),
            "key file ACL: {:?}",
            crate::windows_support::acl_sddl(&paths.key_file)
        );
        assert!(
            has_owner_only_acl(&paths.config_dir, true),
            "config ACL: {:?}",
            crate::windows_support::acl_sddl(&paths.config_dir)
        );
        let ciphertext = fs::read(&paths.key_file).unwrap();
        assert!(ciphertext.starts_with(SECRET_MAGIC));
        assert!(
            !ciphertext
                .windows(FAKE_KEY.len())
                .any(|window| window == FAKE_KEY.as_bytes()),
            "the plaintext key must never appear in the key file"
        );
        assert_ne!(ciphertext, format!("{FAKE_KEY}\n").into_bytes());

        let loaded = load(&paths, &env);
        assert_eq!(
            loaded.key.as_ref().expect("stored key loads").expose(),
            FAKE_KEY
        );
        assert_eq!(loaded.source, Some(KeySource::File(paths.key_file.clone())));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!format!("{loaded:?}").contains(FAKE_KEY));

        // Updating replaces the ciphertext atomically and still round-trips.
        let other = "another-fake-key-for-update";
        store(&paths, &format!("  {other}  ")).unwrap();
        let loaded = load(&paths, &env);
        assert_eq!(loaded.key.as_ref().unwrap().expose(), other);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let ciphertext = fs::read(&paths.key_file).unwrap();
        assert!(
            !ciphertext
                .windows(FAKE_KEY.len())
                .any(|window| window == FAKE_KEY.as_bytes())
        );
        assert!(
            !ciphertext
                .windows(other.len())
                .any(|window| window == other.as_bytes())
        );
    }

    #[test]
    fn plaintext_foreign_and_corrupt_key_files_fail_closed_without_echoing_content() {
        let (home, paths, env) = scratch();
        fs::create_dir_all(&paths.config_dir).unwrap();

        // A plaintext or legacy key file is refused rather than accepted.
        fs::write(&paths.key_file, format!("{FAKE_KEY}\n")).unwrap();
        let loaded = load(&paths, &env);
        assert!(loaded.key.is_none(), "plaintext key must not load");
        assert!(loaded.source.is_none());
        assert!(!loaded.warnings.is_empty());
        assert!(!format!("{loaded:?}").contains(FAKE_KEY));
        assert!(!loaded.warnings.join(" ").contains(FAKE_KEY));
        let error = read_key(&paths.key_file).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(!error.to_string().contains(FAKE_KEY));
        // Make sure the scratch home is only used for this test's tempdir.
        assert!(home.path().exists());

        // A correctly-prefixed but truncated/garbage blob fails closed.
        let mut corrupt = SECRET_MAGIC.to_vec();
        corrupt.extend_from_slice(FAKE_KEY.as_bytes());
        fs::write(&paths.key_file, &corrupt).unwrap();
        let loaded = load(&paths, &env);
        assert!(loaded.key.is_none());
        assert!(!loaded.warnings.is_empty());
        assert!(!loaded.warnings.join(" ").contains(FAKE_KEY));

        // A real blob with a flipped byte is refused too.
        store(&paths, FAKE_KEY).unwrap();
        let mut valid = fs::read(&paths.key_file).unwrap();
        let last = valid.len() - 1;
        valid[last] ^= 0x01;
        fs::write(&paths.key_file, &valid).unwrap();
        let loaded = load(&paths, &env);
        assert!(loaded.key.is_none());
        assert!(!loaded.warnings.is_empty());
        assert!(!loaded.warnings.join(" ").contains(FAKE_KEY));
        assert!(read_key(&paths.key_file).is_err());
    }

    #[test]
    fn an_unprotected_key_file_warns_about_its_acl_without_leaking_the_key() {
        let (_home, paths, env) = scratch();
        store(&paths, FAKE_KEY).unwrap();
        // Loosen only this scratch file to Everyone full control.
        set_acl_sddl_for_test(&paths.key_file, "D:P(A;;FA;;;WD)").unwrap();
        let loaded = load(&paths, &env);
        assert_eq!(loaded.key.as_ref().map(ApiKey::expose), Some(FAKE_KEY));
        assert!(
            loaded
                .warnings
                .iter()
                .any(|warning| warning.contains("owner-only")),
            "{:?}",
            loaded.warnings
        );
        let warning_text = loaded.warnings.join(" ");
        assert!(!warning_text.contains(FAKE_KEY));
        assert!(!format!("{loaded:?}").contains(FAKE_KEY));
    }

    #[test]
    fn empty_key_store_is_refused_before_creating_a_file() {
        let (_home, paths, env) = scratch();
        let error = store(&paths, "   ").unwrap_err();
        assert_eq!(error, KeyError::Empty);
        assert!(!paths.key_file.exists());
        assert!(load(&paths, &env).warnings.is_empty());
    }
}
