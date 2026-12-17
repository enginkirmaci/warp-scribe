//! The fcitx5 D-Bus client for Warp Scribe's addon.
//!
//! The addon exports `io.github.enginkirmaci.WarpScribe1` at `/warp_scribe`
//! on the session bus under `org.fcitx.Fcitx5` (see docs/adr/0002-focus-token.md).
//! Every call is checked and bounded:
//!
//! * `GetFocusToken` returns the opaque focus-session token (or an empty string
//!   when there is no focused input context) and makes the missing addon
//!   distinguishable from a down fcitx5;
//! * `SetPreeditFor` and `CommitStringFor` return `false` for a stale/empty
//!   token, which maps to [`AddonError::FocusLost`] — never a retarget;
//! * each call has a timeout, and every D-Bus failure is mapped to a distinct
//!   status (`addon_missing`, `fcitx5_down`, `timeout`, `failed`, `focus_lost`).
//!
//! The old `/scribe` object (`io.github.omarchy.Scribe1`) is never called or
//! modified by this client. The connection is injectable
//! ([`ZbusAddonClient::with_connection`]) so tests own both ends of a
//! peer-to-peer Unix socket and never touch the user's session bus or fcitx5.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use thiserror::Error;

/// The fcitx5 session-bus service name.
pub const FCITX_SERVICE: &str = "org.fcitx.Fcitx5";
/// Warp Scribe's addon object path.
pub const ADDON_OBJECT: &str = "/warp_scribe";
/// Warp Scribe's addon interface.
pub const ADDON_INTERFACE: &str = "io.github.enginkirmaci.WarpScribe1";
/// The addon id / library / conf names.
pub const ADDON_ID: &str = "warp_scribe_commit";
pub const ADDON_LIBRARY: &str = "libwarp_scribe_commit.so";
pub const ADDON_CONF: &str = "warp_scribe_commit.conf";
/// The old omarchy-scribe object, kept only as a detectable coexistence fact.
pub const OLD_ADDON_OBJECT: &str = "/scribe";
pub const OLD_ADDON_INTERFACE: &str = "io.github.omarchy.Scribe1";

/// A distinct, user-facing addon failure.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AddonError {
    #[error("fcitx5 addon is not loaded: {0}")]
    AddonMissing(String),
    #[error("fcitx5 is not reachable: {0}")]
    FcitxDown(String),
    #[error("fcitx5 addon did not answer within {0:?}")]
    Timeout(Duration),
    #[error("fcitx5 addon rejected the call: {0}")]
    Failed(String),
    #[error("no focused text input")]
    FocusLost,
}

impl AddonError {
    /// The stable status name the router and `doctor` print.
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::AddonMissing(_) => "addon_missing",
            Self::FcitxDown(_) => "fcitx5_down",
            Self::Timeout(_) => "timeout",
            Self::Failed(_) => "failed",
            Self::FocusLost => "focus_lost",
        }
    }

    pub fn is_focus_lost(&self) -> bool {
        matches!(self, Self::FocusLost)
    }
}

/// The boxed future the object-safe client trait returns.
pub type AddonFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The injection surface above the D-Bus client. The router (T16) and tests
/// can implement it without zbus; [`ZbusAddonClient`] is the production one.
pub trait AddonClient: Send + Sync {
    /// Raw `GetFocusToken`: an empty string means no focused input context.
    fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>>;

    /// Like [`AddonClient::focus_token`], but an empty token is
    /// [`AddonError::FocusLost`].
    fn checked_focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        Box::pin(async move {
            let token = self.focus_token().await?;
            if token.is_empty() {
                Err(AddonError::FocusLost)
            } else {
                Ok(token)
            }
        })
    }

    /// Token-checked preedit. A `false` reply is [`AddonError::FocusLost`].
    fn set_preedit_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>>;

    /// Token-checked commit. A `false` reply is [`AddonError::FocusLost`].
    fn commit_string_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>>;

    /// Probe that the addon is loaded, without requiring a focused context.
    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>>;
}

impl<T: AddonClient + ?Sized> AddonClient for std::sync::Arc<T> {
    fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        (**self).focus_token()
    }

    fn checked_focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        (**self).checked_focus_token()
    }

    fn set_preedit_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        (**self).set_preedit_for(token, text)
    }

    fn commit_string_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        (**self).commit_string_for(token, text)
    }

    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
        (**self).probe()
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    #[zbus::proxy(
        interface = "io.github.enginkirmaci.WarpScribe1",
        default_service = "org.fcitx.Fcitx5",
        default_path = "/warp_scribe"
    )]
    trait WarpScribe {
        #[zbus(name = "GetFocusToken")]
        fn get_focus_token(&self) -> zbus::Result<String>;

        #[zbus(name = "SetPreeditFor")]
        fn set_preedit_for(&self, token: &str, text: &str) -> zbus::Result<bool>;

        #[zbus(name = "CommitStringFor")]
        fn commit_string_for(&self, token: &str, text: &str) -> zbus::Result<bool>;
    }

    /// The production zbus client for Warp Scribe's addon.
    #[derive(Clone)]
    pub struct ZbusAddonClient {
        connection: zbus::Connection,
        timeout: Duration,
    }

    impl std::fmt::Debug for ZbusAddonClient {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_struct("ZbusAddonClient")
                .field("timeout", &self.timeout)
                .finish_non_exhaustive()
        }
    }

    impl ZbusAddonClient {
        /// Open the user's session bus. A failed connection is `FcitxDown`; a
        /// connect that exceeds `timeout` is `Timeout`.
        pub async fn connect(timeout: Duration) -> Result<Self, AddonError> {
            let connection = tokio::time::timeout(timeout, zbus::Connection::session())
                .await
                .map_err(|_| AddonError::Timeout(timeout))?
                .map_err(|error| AddonError::FcitxDown(error.to_string()))?;
            Ok(Self {
                connection,
                timeout,
            })
        }

        /// Build a client over an already-open connection. Tests use this with a
        /// peer-to-peer fake service; production uses [`ZbusAddonClient::connect`].
        pub fn with_connection(connection: zbus::Connection, timeout: Duration) -> Self {
            Self {
                connection,
                timeout,
            }
        }

        pub fn timeout(&self) -> Duration {
            self.timeout
        }

        async fn proxy(&self) -> Result<WarpScribeProxy<'_>, AddonError> {
            tokio::time::timeout(self.timeout, WarpScribeProxy::new(&self.connection))
                .await
                .map_err(|_| AddonError::Timeout(self.timeout))?
                .map_err(|error| map_call_error(error, self.timeout))
        }

        async fn call<T>(
            &self,
            future: impl Future<Output = zbus::Result<T>>,
        ) -> Result<T, AddonError> {
            tokio::time::timeout(self.timeout, future)
                .await
                .map_err(|_| AddonError::Timeout(self.timeout))?
                .map_err(|error| map_call_error(error, self.timeout))
        }

        /// Raw `GetFocusToken`; an empty string means there is no focused input
        /// context (still a healthy addon).
        pub async fn focus_token(&self) -> Result<String, AddonError> {
            let proxy = self.proxy().await?;
            self.call(proxy.get_focus_token()).await
        }

        /// `GetFocusToken` where an empty token is [`AddonError::FocusLost`].
        pub async fn checked_focus_token(&self) -> Result<String, AddonError> {
            let token = self.focus_token().await?;
            if token.is_empty() {
                Err(AddonError::FocusLost)
            } else {
                Ok(token)
            }
        }

        /// Token-checked preedit. A `false` reply is [`AddonError::FocusLost`].
        pub async fn set_preedit_for(&self, token: &str, text: &str) -> Result<(), AddonError> {
            let proxy = self.proxy().await?;
            if self.call(proxy.set_preedit_for(token, text)).await? {
                Ok(())
            } else {
                Err(AddonError::FocusLost)
            }
        }

        /// Token-checked commit. A `false` reply is [`AddonError::FocusLost`].
        pub async fn commit_string_for(&self, token: &str, text: &str) -> Result<(), AddonError> {
            let proxy = self.proxy().await?;
            if self.call(proxy.commit_string_for(token, text)).await? {
                Ok(())
            } else {
                Err(AddonError::FocusLost)
            }
        }

        /// Verify the addon is loaded without requiring a focused context:
        /// `FocusLost` from an empty token is a healthy addon, not a missing one.
        pub async fn probe(&self) -> Result<(), AddonError> {
            self.focus_token().await.map(|_| ())
        }
    }

    impl AddonClient for ZbusAddonClient {
        fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
            Box::pin(async move { ZbusAddonClient::focus_token(self).await })
        }

        fn checked_focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
            Box::pin(async move { ZbusAddonClient::checked_focus_token(self).await })
        }

        fn set_preedit_for<'a>(
            &'a self,
            token: &'a str,
            text: &'a str,
        ) -> AddonFuture<'a, Result<(), AddonError>> {
            Box::pin(async move { ZbusAddonClient::set_preedit_for(self, token, text).await })
        }

        fn commit_string_for<'a>(
            &'a self,
            token: &'a str,
            text: &'a str,
        ) -> AddonFuture<'a, Result<(), AddonError>> {
            Box::pin(async move { ZbusAddonClient::commit_string_for(self, token, text).await })
        }

        fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
            Box::pin(async move { ZbusAddonClient::probe(self).await })
        }
    }

    /// Turn a D-Bus error into the named status the router and `doctor` use.
    ///
    /// fcitx5 being absent and the addon not being loaded produce different
    /// D-Bus errors; collapsing both into "failed" would make `doctor` guess.
    fn map_call_error(error: zbus::Error, timeout: Duration) -> AddonError {
        if let zbus::Error::MethodError(name, _, _) = &error {
            match name.as_str() {
                "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.UnknownInterface"
                | "org.freedesktop.DBus.Error.UnknownMethod" => {
                    return AddonError::AddonMissing(error.to_string());
                }
                "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
                | "org.freedesktop.DBus.Error.Disconnected"
                | "org.freedesktop.DBus.Error.NoServer" => {
                    return AddonError::FcitxDown(error.to_string());
                }
                "org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout" => {
                    return AddonError::Timeout(timeout);
                }
                _ => {}
            }
        }

        if matches!(
            &error,
            zbus::Error::InputOutput(_) | zbus::Error::Handshake(_) | zbus::Error::Address(_)
        ) {
            AddonError::FcitxDown(error.to_string())
        } else {
            AddonError::Failed(error.to_string())
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::ZbusAddonClient;

/// On non-Linux platforms the Linux fcitx5 addon client does not exist.
/// Keeping a failing capability shim means shared diagnostics can still name
/// the unsupported route without compiling D-Bus or pulling Unix libraries
/// into the Windows build.
#[cfg(not(target_os = "linux"))]
#[derive(Clone)]
pub struct ZbusAddonClient {
    timeout: Duration,
}

#[cfg(not(target_os = "linux"))]
impl std::fmt::Debug for ZbusAddonClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ZbusAddonClient")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

#[cfg(not(target_os = "linux"))]
impl ZbusAddonClient {
    pub async fn connect(timeout: Duration) -> Result<Self, AddonError> {
        Err(AddonError::FcitxDown(format!(
            "the fcitx5 addon is Linux-only (timeout {timeout:?})"
        )))
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

#[cfg(not(target_os = "linux"))]
impl AddonClient for ZbusAddonClient {
    fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        Box::pin(async { Err(AddonError::FcitxDown("Linux-only fcitx5 addon".to_string())) })
    }

    fn set_preedit_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async { Err(AddonError::FcitxDown("Linux-only fcitx5 addon".to_string())) })
    }

    fn commit_string_for<'a>(
        &'a self,
        _token: &'a str,
        _text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async { Err(AddonError::FcitxDown("Linux-only fcitx5 addon".to_string())) })
    }

    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
        Box::pin(async { Err(AddonError::FcitxDown("Linux-only fcitx5 addon".to_string())) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_statuses_are_named_and_distinct() {
        assert_eq!(
            AddonError::AddonMissing("x".into()).status_name(),
            "addon_missing"
        );
        assert_eq!(
            AddonError::FcitxDown("x".into()).status_name(),
            "fcitx5_down"
        );
        assert_eq!(
            AddonError::Timeout(Duration::from_millis(250)).status_name(),
            "timeout"
        );
        assert_eq!(AddonError::Failed("x".into()).status_name(), "failed");
        assert_eq!(AddonError::FocusLost.status_name(), "focus_lost");
        assert_eq!(AddonError::FocusLost.to_string(), "no focused text input");
        assert!(AddonError::FocusLost.is_focus_lost());
        assert!(
            AddonError::Timeout(Duration::from_millis(250))
                .to_string()
                .contains("250")
        );
    }
}
