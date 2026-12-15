// SPDX-License-Identifier: MIT
//
// Fresh generic desktop-notification implementation for Warp Scribe (T28).
// The body sanitation/bounding and Retry action semantics follow the MIT
// omarchy-scribe notification behaviour; no Omarchy shell helper is used.
// See LICENSE/NOTICE.
//! Generic desktop failure notifications with a Retry action (T28).
//!
//! A failed take is worth reporting even when the on-screen card and tones are
//! off. The production [`SystemNotifier`] uses the standard `notify-send`
//! utility (libnotify): when the server supports actions it waits for the
//! `Retry` action and reports it so the controller can enqueue `retry_last`;
//! when the utility/server cannot do actions, or an action notification fails,
//! it falls back to a plain notification. The body is the already-sanitized
//! error sentence, collapsed to one bounded line; no transcript, API key or
//! media title is ever added. All tests use fake backends/programs.

use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use thiserror::Error;

/// App name shown by the desktop notification server.
pub const APP_NAME: &str = "Warp Scribe";
/// Fixed headline; never a transcript, track title or window title.
pub const HEADLINE: &str = "Dictation failed";
/// Fixed headline for lost-live/copy notices (no Retry action).
pub const NOTICE_SUMMARY: &str = "Dictation notice";
/// Action id emitted by the Retry button.
pub const RETRY_ACTION_ID: &str = "retry";
/// Visible label of the Retry action.
pub const RETRY_ACTION_LABEL: &str = "Retry";
/// Body bound in characters (one ellipsis is added when truncating).
pub const MAX_BODY_CHARS: usize = 300;
/// Fallback sentence for an empty error.
const EMPTY_BODY: &str = "The session ended with an error.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub id: String,
    pub label: String,
}

impl Action {
    pub fn retry() -> Self {
        Self {
            id: RETRY_ACTION_ID.to_string(),
            label: RETRY_ACTION_LABEL.to_string(),
        }
    }
}

/// One notification request. `Debug` redacts the body so a stray log line
/// cannot print an error sentence/transcript.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<Action>,
}

impl Request {
    pub fn failure(message: &str, with_retry_action: bool) -> Self {
        Self {
            app_name: APP_NAME.to_string(),
            summary: HEADLINE.to_string(),
            body: notification_body(message),
            actions: if with_retry_action {
                vec![Action::retry()]
            } else {
                Vec::new()
            },
        }
    }

    /// A plain lost-live/focus-loss/copy notice: no Retry action, fixed
    /// headline, sanitized bounded body. Router messages never contain the
    /// transcript, and callers must not pass keys/titles here.
    pub fn notice(message: &str) -> Self {
        Self {
            app_name: APP_NAME.to_string(),
            summary: NOTICE_SUMMARY.to_string(),
            body: notification_body(message),
            actions: Vec::new(),
        }
    }
}

/// Production-safe [`crate::inject::Notifier`] adapter for Router messages
/// (lost live, focus change/copy, insertion failed). It sends a plain generic
/// notification with no Retry action and no transcript/key/title, and never
/// blocks or fails dictation: the backend call runs on the current tokio
/// runtime in the background, or on a detached thread when no runtime exists.
/// Backend errors are ignored.
#[derive(Clone)]
pub struct InjectionNotifier {
    backend: Arc<dyn Backend>,
}

impl InjectionNotifier {
    pub fn new(backend: Arc<dyn Backend>) -> Self {
        Self { backend }
    }

    /// The production adapter over the standard `notify-send` backend.
    pub fn system() -> Self {
        Self::new(Arc::new(SystemNotifier::new()))
    }
}

impl std::fmt::Debug for InjectionNotifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("InjectionNotifier(<plain notice backend>)")
    }
}

impl crate::inject::Notifier for InjectionNotifier {
    fn notify(&self, message: &str) {
        let request = Request::notice(message);
        let backend = self.backend.clone();
        let send = async move {
            let _ = backend.notify(&request).await;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(send);
        } else {
            let _ = std::thread::Builder::new()
                .name("warp-scribe-notify".to_string())
                .spawn(move || {
                    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        runtime.block_on(send);
                    }
                });
        }
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Request")
            .field("app_name", &self.app_name)
            .field("summary", &self.summary)
            .field("body_chars", &self.body.chars().count())
            .field("actions", &self.actions)
            .finish()
    }
}

/// Collapse an error sentence to one bounded line. This is the only text put
/// into a failure notification; callers must not pass transcript/key/title
/// data (session errors already guarantee that).
pub fn notification_body(message: &str) -> String {
    let one_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.is_empty() {
        return EMPTY_BODY.to_string();
    }
    if one_line.chars().count() <= MAX_BODY_CHARS {
        return one_line;
    }
    let mut body: String = one_line.chars().take(MAX_BODY_CHARS).collect();
    body.push('…');
    body
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The user chose an action; the id is one of the request's actions.
    Action(String),
    /// Shown without a chosen action (dismissed, timed out, or plain fallback).
    Dismissed,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NotifyError {
    #[error("desktop notifications are unavailable: {0}")]
    Unavailable(String),
    #[error("the notification could not be shown: {0}")]
    Failed(String),
}

/// The notification backend seam. Production uses [`SystemNotifier`]; tests
/// inject a fake that records requests and scripts the chosen action.
pub type NotifyFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Backend: Send + Sync + 'static {
    /// Whether the server/utility can present a Retry action. When false the
    /// controller sends a plain notification (empty `actions`).
    fn actions_supported<'a>(&'a self) -> NotifyFuture<'a, bool>;
    /// Show one notification. For a request with actions, wait for the chosen
    /// action (bounded by the implementation) and return it.
    fn notify<'a>(&'a self, request: &'a Request)
    -> NotifyFuture<'a, Result<Outcome, NotifyError>>;
}

/// Production backend using the standard `notify-send` utility. No shell is
/// invoked: arguments are passed directly, body goes as an argument, and an
/// action-mode failure falls back to one plain notification.
#[derive(Debug, Clone)]
pub struct SystemNotifier {
    program: OsString,
}

impl Default for SystemNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemNotifier {
    pub fn new() -> Self {
        Self {
            program: OsString::from("notify-send"),
        }
    }

    /// Explicit program path; tests use a fake script. Production never does.
    pub fn with_program(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
        }
    }

    async fn command_output(&self, args: &[OsString]) -> Result<std::process::Output, String> {
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        command.output().await.map_err(|error| error.to_string())
    }

    async fn supports_actions(&self) -> bool {
        let output = self.command_output(&[OsString::from("--help")]).await;
        match output {
            Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .any(|word| word == "--action" || word.starts_with("--action=")),
            _ => false,
        }
    }

    fn base_args(request: &Request) -> Vec<OsString> {
        vec![
            OsString::from("--app-name"),
            OsString::from(&request.app_name),
            OsString::from("--urgency"),
            OsString::from("normal"),
        ]
    }

    async fn plain(&self, request: &Request) -> Result<Outcome, NotifyError> {
        let mut args = Self::base_args(request);
        args.push(OsString::from(&request.summary));
        args.push(OsString::from(&request.body));
        match self.command_output(&args).await {
            Ok(output) if output.status.success() => Ok(Outcome::Dismissed),
            Ok(output) => Err(NotifyError::Failed(format!(
                "notify-send exited {}",
                output.status
            ))),
            Err(error) => Err(NotifyError::Unavailable(error)),
        }
    }
}

impl Backend for SystemNotifier {
    fn actions_supported<'a>(&'a self) -> NotifyFuture<'a, bool> {
        Box::pin(async move { self.supports_actions().await })
    }

    fn notify<'a>(
        &'a self,
        request: &'a Request,
    ) -> NotifyFuture<'a, Result<Outcome, NotifyError>> {
        Box::pin(async move {
            if request.actions.is_empty() {
                return self.plain(request).await;
            }
            let mut args = Self::base_args(request);
            args.push(OsString::from("--wait"));
            for action in &request.actions {
                args.push(OsString::from(format!(
                    "--action={}={}",
                    action.id, action.label
                )));
            }
            args.push(OsString::from(&request.summary));
            args.push(OsString::from(&request.body));
            match self.command_output(&args).await {
                Ok(output) if output.status.success() => {
                    let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if request.actions.iter().any(|action| action.id == selected) {
                        Ok(Outcome::Action(selected))
                    } else {
                        Ok(Outcome::Dismissed)
                    }
                }
                // The server/utility did not support the action form (or the
                // action wait failed): show the plain notification once.
                Ok(_) | Err(_) => self.plain(request).await,
            }
        })
    }
}

/// Build the fatal-failure request according to the backend's action support
/// and show it, running `on_action` when an action is selected. Used by the
/// controller; returns whether a notification was shown with an action.
pub async fn show_failure(
    backend: &dyn Backend,
    message: &str,
    mut on_action: impl FnMut(&str),
) -> Result<Outcome, NotifyError> {
    let supported = backend.actions_supported().await;
    let request = Request::failure(message, supported);
    let outcome = backend.notify(&request).await?;
    if let Outcome::Action(id) = &outcome {
        on_action(id);
    }
    Ok(outcome)
}

/// Path helper for tests/diagnostics.
pub fn notify_send_hint() -> PathBuf {
    PathBuf::from("notify-send")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_body_is_one_bounded_line() {
        assert_eq!(notification_body("a\n  b\tc"), "a b c");
        assert_eq!(notification_body(" \n "), EMPTY_BODY);
        let long = "x".repeat(MAX_BODY_CHARS + 10);
        let body = notification_body(&long);
        assert_eq!(body.chars().count(), MAX_BODY_CHARS + 1);
        assert!(body.ends_with('…'));
    }

    #[test]
    fn failure_request_has_fixed_title_and_no_extra_state() {
        let request = Request::failure("network failed", true);
        assert_eq!(request.app_name, APP_NAME);
        assert_eq!(request.summary, HEADLINE);
        assert_eq!(request.actions, vec![Action::retry()]);
        let debug = format!("{request:?}");
        assert!(!debug.contains("network failed"), "{debug}");

        let plain = Request::failure("network failed", false);
        assert!(plain.actions.is_empty());
    }
}
