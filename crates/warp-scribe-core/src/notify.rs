// SPDX-License-Identifier: MIT
//
// Fresh generic desktop-notification implementation for Warp Scribe (T28).
// The body sanitation/bounding and Retry action semantics follow the MIT
// omarchy-scribe notification behaviour; no Omarchy shell helper is used.
// See LICENSE/NOTICE.
//! Generic desktop failure notifications with a Retry action (T28).
//!
//! A failed take is worth reporting even when the on-screen card and tones are
//! off. On non-Windows platforms the production [`SystemNotifier`] uses the
//! standard `notify-send` utility (libnotify): when the server supports actions
//! it waits for the `Retry` action and reports it so the controller can
//! enqueue `retry_last`; when the utility/server cannot do actions, or an
//! action notification fails, it falls back to a plain notification. On
//! Windows (D6) it sends one plain WinRT toast through the platform kit's
//! `desktop_notify::publish`; Retry actions are not advertised there. The body
//! is the already-sanitized error sentence, collapsed to one bounded line; no
//! transcript, API key or media title is ever added. All automated tests use
//! fake backends/programs/publishers and never display a real notification.

#[cfg(not(windows))]
use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
#[cfg(windows)]
use std::time::Duration;

use thiserror::Error;
#[cfg(windows)]
use warpui_kit_platform::desktop_notify::{DesktopNotice, Severity};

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

    /// The production adapter over the platform [`SystemNotifier`] backend
    /// (`notify-send` on non-Windows, a plain WinRT toast on Windows).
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
    let printable: String = message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let one_line = printable.split_whitespace().collect::<Vec<_>>().join(" ");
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

/// Production notification backend. On non-Windows platforms it uses the
/// standard `notify-send` utility: no shell is invoked, arguments are passed
/// directly, the body goes as an argument, and an action-mode failure falls
/// back to one plain notification. On Windows it sends one plain WinRT toast
/// through the platform kit and never advertises or attempts Retry actions.
#[cfg(not(windows))]
#[derive(Debug, Clone)]
pub struct SystemNotifier {
    program: OsString,
}

/// The Windows publisher seam: the production value calls the platform kit's
/// `desktop_notify::publish`; tests inject a recording fake so no real toast is
/// ever displayed automatically.
#[cfg(windows)]
type ToastPublisher = Arc<dyn Fn(&DesktopNotice) -> Result<(), String> + Send + Sync>;

#[cfg(windows)]
#[derive(Clone)]
pub struct SystemNotifier {
    publisher: ToastPublisher,
}

#[cfg(windows)]
impl fmt::Debug for SystemNotifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SystemNotifier(plain Windows toast)")
    }
}

impl Default for SystemNotifier {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(windows))]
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

#[cfg(not(windows))]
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

/// Windows (D6): reliable Retry activation for a toast is not proven, so Retry
/// is never advertised and any request is shown as a single plain toast.
#[cfg(windows)]
impl SystemNotifier {
    /// Production backend: a plain WinRT toast through the platform kit
    /// (PowerShell's whitelisted AppUserModelID, so no Start-menu registration
    /// is needed).
    pub fn new() -> Self {
        let publisher: ToastPublisher =
            Arc::new(|notice: &DesktopNotice| warpui_kit_platform::desktop_notify::publish(notice));
        Self { publisher }
    }

    /// Recording publisher for tests; never displays a real toast.
    #[cfg(test)]
    fn with_publisher(
        publisher: impl Fn(&DesktopNotice) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            publisher: Arc::new(publisher),
        }
    }
}

/// Errors are deliberately a fixed sentence: the raw publisher error is never
/// echoed, so no notification body, headline or OS-provided text can leak into
/// `NotifyError`'s `Debug`/`Display` output or a log line.
#[cfg(windows)]
const SAFE_TOAST_FAILURE: &str = "the desktop toast could not be shown";

/// Own-COM-init guard for the blocking toast worker. The kit publishes on the
/// calling thread; an MTA keeps WinRT activation independent of the tokio
/// worker's apartment state.
#[cfg(windows)]
struct ToastApartment {
    owned: bool,
}

#[cfg(windows)]
impl ToastApartment {
    fn enter() -> Self {
        use windows::Win32::Foundation::S_OK;
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

        // SAFETY: no reserved pointer, current blocking worker thread only.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // S_FALSE (already initialized) and RPC_E_CHANGED_MODE (another
        // apartment already owns the thread) must not be uninitialized by us.
        Self {
            owned: result == S_OK,
        }
    }
}

#[cfg(windows)]
impl Drop for ToastApartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx on this thread.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Build the plain toast for a request. The fixed headline is the title and
/// the already-bounded body is the only text; actions are never serialized.
#[cfg(windows)]
fn plain_toast(request: &Request) -> DesktopNotice {
    DesktopNotice {
        severity: if request.summary == HEADLINE {
            Severity::Error
        } else {
            Severity::Info
        },
        summary: request.summary.clone(),
        body: request.body.clone(),
    }
}

/// Longest a single toast publish may take before it is reported as failed.
#[cfg(windows)]
const TOAST_TIMEOUT: Duration = Duration::from_secs(2);

/// Run the synchronous WinRT publish on a blocking worker and wait for at most
/// [`TOAST_TIMEOUT`]. Without a tokio runtime a named detached thread is used.
#[cfg(windows)]
async fn publish_on_worker(publisher: ToastPublisher, notice: DesktopNotice) -> Result<(), String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let job = move || {
        let _apartment = ToastApartment::enter();
        let _ = sender.send(publisher(&notice));
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // Dropping the join handle detaches the worker; a publish that
        // outlives the bound finishes on its own and its late result is ignored.
        drop(handle.spawn_blocking(job));
        match tokio::time::timeout(TOAST_TIMEOUT, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the toast worker stopped unexpectedly".to_string()),
            Err(_) => Err("the toast timed out".to_string()),
        }
    } else {
        let mut builder = std::thread::Builder::new();
        builder = builder.name("warp-scribe-toast".to_string());
        drop(
            builder
                .spawn(job)
                .map_err(|error| format!("cannot start the toast worker: {error}"))?,
        );
        receiver
            .await
            .map_err(|_| "the toast worker stopped unexpectedly".to_string())?
    }
}

#[cfg(windows)]
impl Backend for SystemNotifier {
    fn actions_supported<'a>(&'a self) -> NotifyFuture<'a, bool> {
        // Reliable Retry activation is not proven for WinRT toasts (D6).
        Box::pin(async { false })
    }

    fn notify<'a>(
        &'a self,
        request: &'a Request,
    ) -> NotifyFuture<'a, Result<Outcome, NotifyError>> {
        Box::pin(async move {
            // A request that still carries actions (or a controller that did
            // not ask first) is shown as exactly one plain toast.
            let notice = plain_toast(request);
            match publish_on_worker(self.publisher.clone(), notice).await {
                Ok(()) => Ok(Outcome::Dismissed),
                Err(_) => Err(NotifyError::Failed(SAFE_TOAST_FAILURE.to_string())),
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
        assert_eq!(notification_body("a\u{0000}b\u{001b}c\u{0007}d"), "a b c d");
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

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::sync::Mutex;

    fn recording(
        publisher: impl Fn(&DesktopNotice) -> Result<(), String> + Send + Sync + 'static,
    ) -> (SystemNotifier, Arc<Mutex<Vec<DesktopNotice>>>) {
        let seen: Arc<Mutex<Vec<DesktopNotice>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let notifier = SystemNotifier::with_publisher(move |notice| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(notice.clone());
            publisher(notice)
        });
        (notifier, seen)
    }

    #[tokio::test]
    async fn windows_backend_never_advertises_actions_and_sends_one_plain_error_toast() {
        let (notifier, seen) = recording(|_| Ok(()));
        assert!(
            !notifier.actions_supported().await,
            "Retry activation is not proven on Windows (D6)"
        );
        let request = Request::failure("network failed with fixture text", true);
        assert_eq!(request.actions, vec![Action::retry()]);
        let outcome = notifier
            .notify(&request)
            .await
            .expect("plain toast succeeds");
        assert_eq!(outcome, Outcome::Dismissed);
        let notices = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(
            notices.len(),
            1,
            "an action request falls back to one plain toast"
        );
        let notice = &notices[0];
        assert_eq!(notice.summary, HEADLINE);
        assert_eq!(notice.body, request.body);
        assert_eq!(notice.severity, Severity::Error);
        assert_eq!(request.app_name, APP_NAME);
        assert!(
            !notice.body.contains("retry") && !notice.summary.contains("retry"),
            "no action label is added to the plain toast"
        );
        assert!(!format!("{notifier:?}").contains(&request.body));
    }

    #[tokio::test]
    async fn windows_backend_routes_notices_as_one_plain_info_toast() {
        let (notifier, seen) = recording(|_| Ok(()));
        let request = Request::notice("Focus changed; transcript copied instead of inserted");
        let outcome = notifier
            .notify(&request)
            .await
            .expect("plain toast succeeds");
        assert_eq!(outcome, Outcome::Dismissed);
        let notices = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].summary, NOTICE_SUMMARY);
        assert_eq!(notices[0].body, request.body);
        assert_eq!(notices[0].severity, Severity::Info);
        assert!(request.actions.is_empty());
    }

    #[tokio::test]
    async fn windows_backend_failure_is_safe_and_never_echoes_the_body() {
        // Simulate even a hostile OS error that repeats the notice body.
        let (notifier, seen) =
            recording(|notice| Err(format!("raw OS diagnostic: {}", notice.body)));
        let request = Request::failure("fixture-secret-body", false);
        let error = notifier
            .notify(&request)
            .await
            .expect_err("publisher failure is reported");
        assert_eq!(error, NotifyError::Failed(SAFE_TOAST_FAILURE.to_string()));
        let display = error.to_string();
        let debug = format!("{error:?}");
        for rendered in [&display, &debug] {
            assert!(!rendered.contains("fixture-secret-body"), "{rendered}");
            assert!(!rendered.contains("raw OS diagnostic"), "{rendered}");
        }
        assert_eq!(
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1,
            "the failed attempt was not retried"
        );
    }
}
